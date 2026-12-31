#![allow(clippy::unwrap_used)]

mod screen;

use std::time::Duration;

use gpui_kit::{
    AppContext, FontWeight, Role as ElementRole, Styled, TestAppContext, VisualTestContext,
    base::Root,
    component::WindowExt,
    px, size,
    test::{TestEventExt, TestQueryExt, TestWindowExt},
};
use runtime_app::{
    network::{Network, set},
    theme,
    widgets::list_entry,
    window::{Page, SettingsWindow, Start},
};
use runtime_client::{Connection, Lost, Remedy, Request, Update};
use runtime_protocol::{
    account::{
        AccountStatus, ChoiceState, ChoiceStatus, Login, LoginState, LoginStatus, OfferedModel,
        RouteStatus, SignInEvent, SignInPage,
    },
    command::{Command, FromServer, HarnessState, HarnessSummary, Picture, Reply, SecretChange},
    id::{AccountId, GroupId, HarnessId, MachineId, ModelId, RouteId},
    mcp::Secret,
    settings::{Account, Group, Machine, Role, Route, SettingId},
};
use screen::{
    CHANGED_ELSEWHERE, Screen, atlas, atlas_summary, choice, new_network, no_group, read, refused,
    route, subscription,
};
use serde_json::Value;
use tokio::sync::mpsc::{self, error::TryRecvError};
use ui_appearance::palette;

fn claude_code() -> HarnessSummary {
    HarnessSummary {
        harness: HarnessId::new("claude"),
        account: None,
        sandboxed: true,
        name: "Claude Code".to_owned(),
        state: HarnessState::SignedOut {
            command: "claude login".to_owned(),
        },
        takes_images: true,
        models: Vec::new(),
    }
}

/// The first state is of chats in a sandbox.
fn logins(account: AccountId, states: [LoginState; 2]) -> AccountStatus {
    let logins = [true, false].into_iter().zip(states);
    let logins = logins.map(|(sandboxed, state)| LoginStatus {
        machine: atlas(),
        sandboxed,
        state,
    });
    AccountStatus {
        account,
        logins: logins.collect(),
        key_works: None,
        usage: Vec::new(),
        usage_read_at: None,
        spending: None,
        credits_left: None,
        through_runtime: None,
    }
}

#[gpui_kit::test]
fn the_shown_page_keeps_its_colour_under_the_pointer(cx: &mut TestAppContext) {
    let screen = Screen::open(Page::Policies, new_network(), cx);
    for (page, is_shown) in [("Policies", true), ("Routes", false)] {
        let top = screen.act(cx, |window, cx| {
            let named = window.find_all_by_label(page).into_iter();
            let mut links = named.filter(|named| named.role() == Some(ElementRole::Link));
            let bounds = links.next().unwrap().bounds();
            window.pointer_move(bounds.center(), None, cx);
            f32::from(bounds.top())
        });
        let is_drawn_in = screen.act(cx, |window, cx| {
            let colours = *palette(cx);
            let quads = window.painted_quads();
            let scale = window.scale_factor();
            [colours.selected, colours.hover].map(|colour| {
                quads.iter().any(|quad| {
                    let is_here = (quad.bounds.origin.y.0 / scale - top).abs() < 1.;
                    is_here && quad.background == colour.into()
                })
            })
        });
        assert_eq!(is_drawn_in, [is_shown, !is_shown], "{page}");
    }
}

#[gpui_kit::test]
fn the_shown_entry_of_a_list_is_bold(cx: &mut TestAppContext) {
    let screen = Screen::open(Page::Policies, new_network(), cx);
    let weights = screen.act(cx, |_, cx| {
        [true, false].map(|is_shown| {
            let mut entry = list_entry("entry", "Willow", is_shown, cx);
            entry.style().text.font_weight
        })
    });
    assert_eq!(weights, [Some(FontWeight::SEMIBOLD), None]);
}

#[gpui_kit::test]
fn a_network_of_one_is_started_and_its_pages_show(cx: &mut TestAppContext) {
    let mut screen = Screen::open(Page::Accounts, Vec::new(), cx);
    assert!(screen.sees("Join your network", cx));

    screen.click("Start a new network", cx);
    screen.click("Start network", cx);
    let (command, answer) = screen.asked_one(cx);
    assert!(matches!(command, Command::CreateNetwork { name } if !name.is_empty()));

    let started = new_network().into_iter();
    screen.runtime.settings = started.map(|(id, value)| (id, value.unwrap())).collect();
    screen.runtime.machines = vec![atlas_summary()];
    answer.send(Ok(Reply::Done)).unwrap();
    assert!(screen.asked(cx).is_empty());
    assert!(screen.sees("Add account", cx));
}

#[gpui_kit::test]
fn a_network_is_joined_once_the_pictures_match(cx: &mut TestAppContext) {
    let mut screen = Screen::open(Page::Accounts, Vec::new(), cx);
    screen.click("Join", cx);
    assert!(screen.sees("Enter the code from the other computer", cx));

    screen.click("Name of this computer", cx);
    screen.press("ctrl-a", cx);
    screen.write("willow", cx);

    screen.click("Code from another computer", cx);
    screen.write("7F3K-Q9TD", cx);
    screen.press("enter", cx);
    let (command, answer) = screen.asked_one(cx);
    assert_eq!(
        command,
        Command::JoinNetwork {
            code: "7F3K-Q9TD".to_owned(),
            name: Some("willow".to_owned()),
        }
    );
    let pictures = vec![Picture {
        number: 0,
        name: "Dog".to_owned(),
    }];
    let machine = MachineId::new("orion-id");
    answer
        .send(Ok(Reply::Joining { machine, pictures }))
        .unwrap();
    assert!(screen.sees("Dog", cx));

    screen.click("They match", cx);
    let (command, _answer) = screen.asked_one(cx);
    assert_eq!(command, Command::ConfirmNetwork);

    screen.click("They don't match", cx);
    assert!(screen.sees(
        "Someone may be in between. Get a new code and try again",
        cx
    ));
    let connection = screen.runtime.apart[0].try_recv();
    assert!(matches!(connection, Err(TryRecvError::Disconnected)));
}

/// Follows a sign-in that is open until it has finished.
fn finish_sign_in(screen: &mut Screen, cx: &mut TestAppContext) {
    screen.sign_in(SignInEvent::Page(SignInPage {
        address: Secret::new("https://example.com/sign-in"),
        code: None,
        gives_code: true,
    }));
    assert!(screen.sees("Open sign-in page", cx));

    screen.write("a-code", cx);
    screen.press("enter", cx);
    let (command, answer) = screen.asked_one(cx);
    assert_eq!(command, Command::SendSignInInput(Secret::new("a-code\r")));
    answer.send(Ok(Reply::Done)).unwrap();
    screen.sign_in(SignInEvent::Finished);
    assert!(screen.asked(cx).is_empty());
    cx.executor().advance_clock(Duration::from_secs(1));
    assert!(!screen.sees("Open sign-in page", cx));
}

#[gpui_kit::test]
fn an_added_account_can_be_signed_in_to_for_one_kind_of_chats_only(cx: &mut TestAppContext) {
    let mut screen = Screen::open(Page::Accounts, new_network(), cx);
    screen.click("Add account", cx);
    screen.click("Claude Code", cx);
    screen.click("Sign in", cx);

    let changes = screen.saved(cx);
    let (SettingId::Account(id), _) = changes[0] else {
        panic!("not an account");
    };
    assert!(screen.asked(cx).is_empty());
    assert!(screen.sees("Chats in a sandbox: Not signed in", cx));
    assert!(screen.sees("Chats without a sandbox: Not signed in", cx));

    screen.click("Sign in: Chats in a sandbox", cx);
    let (command, answer) = screen.asked_one(cx);
    let Command::StartSignIn(login) = command else {
        panic!("not a sign-in: {command:?}");
    };
    assert_eq!((login.account, login.sandboxed), (Some(id), true));
    answer.send(Ok(Reply::Done)).unwrap();
    finish_sign_in(&mut screen, cx);
    assert!(screen.sees("Chats in a sandbox: Signed in", cx));
    assert!(screen.sees("Chats without a sandbox: Not signed in", cx));

    screen.click("Done", cx);
    cx.executor().advance_clock(Duration::from_secs(1));
    assert!(screen.asked(cx).is_empty());
    assert!(!screen.sees("Chats in a sandbox: Signed in", cx));
    assert!(screen.sees("Claude Code, claude", cx));
}

#[gpui_kit::test]
fn a_machine_with_one_of_the_two_logins_names_it_and_can_get_the_other(cx: &mut TestAppContext) {
    let (id, account) = subscription("Personal");
    let settings = [new_network(), account].concat();
    let mut screen = Screen::open(Page::Accounts, settings, cx);
    let (signed_in, signed_out) = (LoginState::SignedIn, LoginState::SignedOut);
    let cases = [
        (
            [signed_in, signed_out],
            "atlas, signed in for chats in a sandbox only",
            "Sign in: Chats without a sandbox",
        ),
        (
            [signed_out, signed_in],
            "atlas, signed in for chats without a sandbox only",
            "Sign in: Chats in a sandbox",
        ),
    ];
    for (states, chip, other) in cases {
        let has_sandbox = states[0] == signed_in;
        screen.runtime.accounts = vec![logins(id, states)];
        screen.read_again(cx);
        screen.choose(chip, "Sign in", cx);
        screen.click(other, cx);
        let (command, _answer) = screen.asked_one(cx);
        assert!(matches!(command, Command::StartSignIn(login) if login.sandboxed != has_sandbox));

        screen.click("Cancel", cx);
        assert_eq!(screen.asked_one(cx).0, Command::CancelSignIn);
        cx.executor().advance_clock(Duration::from_secs(1));
        assert!(screen.sees(other, cx));
        screen.click("Done", cx);
        cx.executor().advance_clock(Duration::from_secs(1));

        screen.choose(chip, "Sign out", cx);
        let (command, answer) = screen.asked_one(cx);
        assert!(matches!(command, Command::SignOut(login) if login.sandboxed == has_sandbox));
        answer.send(Ok(Reply::Done)).unwrap();
        assert!(screen.asked(cx).is_empty());
    }
}

#[gpui_kit::test]
fn an_expired_login_asks_for_a_new_sign_in_beside_one_that_works(cx: &mut TestAppContext) {
    let (id, account) = subscription("Personal");
    let settings = [new_network(), account].concat();
    let mut screen = Screen::open(Page::Accounts, settings, cx);
    let (works, expired) = (LoginState::SignedIn, LoginState::Expired);
    let (sandbox, other) = ("Chats in a sandbox", "Chats without a sandbox");
    for (states, broken, working) in [
        ([expired, works], sandbox, other),
        ([works, expired], other, sandbox),
    ] {
        screen.runtime.accounts = vec![logins(id, states)];
        screen.read_again(cx);
        screen.click("atlas: sign in again", cx);
        assert!(screen.sees(&format!("{broken}: Expired"), cx));
        assert!(screen.sees(&format!("{working}: Signed in"), cx));

        screen.click(&format!("Sign in again: {broken}"), cx);
        let (command, answer) = screen.asked_one(cx);
        let is_sandbox = broken == sandbox;
        assert!(matches!(command, Command::StartSignIn(login) if login.sandboxed == is_sandbox));
        answer.send(Ok(Reply::Done)).unwrap();
        finish_sign_in(&mut screen, cx);
        assert!(screen.sees(&format!("{broken}: Signed in"), cx));
        screen.click("Done", cx);
        cx.executor().advance_clock(Duration::from_secs(1));
    }
}

#[gpui_kit::test]
fn signing_out_an_expired_login_leaves_the_other_one(cx: &mut TestAppContext) {
    let (id, account) = subscription("Personal");
    let settings = [new_network(), account].concat();
    let mut screen = Screen::open(Page::Accounts, settings, cx);
    let (works, expired) = (LoginState::SignedIn, LoginState::Expired);
    let signed_out = LoginState::SignedOut;
    let (sandbox, other) = ("Chats in a sandbox", "Chats without a sandbox");
    for (states, left, broken, working, chip) in [
        (
            [expired, works],
            [signed_out, works],
            sandbox,
            other,
            "atlas, signed in for chats without a sandbox only",
        ),
        (
            [works, expired],
            [works, signed_out],
            other,
            sandbox,
            "atlas, signed in for chats in a sandbox only",
        ),
    ] {
        screen.runtime.accounts = vec![logins(id, states)];
        screen.read_again(cx);
        screen.click("atlas: sign in again", cx);
        assert!(!screen.sees(&format!("Sign out: {working}"), cx));

        screen.click(&format!("Sign out: {broken}"), cx);
        let (command, answer) = screen.asked_one(cx);
        let is_sandbox = broken == sandbox;
        assert!(matches!(command, Command::SignOut(login) if login.sandboxed == is_sandbox));
        assert!(screen.sees(&format!("{broken}: Not signed in"), cx));

        screen.runtime.accounts = vec![logins(id, left)];
        answer.send(Ok(Reply::Done)).unwrap();
        assert!(screen.asked(cx).is_empty());
        assert!(screen.sees(&format!("{working}: Signed in"), cx));
        assert!(screen.sees(chip, cx));
        assert!(!screen.sees("atlas: sign in again", cx));
        screen.click("Done", cx);
        cx.executor().advance_clock(Duration::from_secs(1));
    }
}

#[gpui_kit::test]
fn a_login_can_be_renewed_from_the_list_of_both(cx: &mut TestAppContext) {
    let (id, account) = subscription("Personal");
    let settings = [new_network(), account].concat();
    let mut screen = Screen::open(Page::Accounts, settings, cx);
    screen.runtime.accounts = vec![logins(id, [LoginState::SignedIn; 2])];
    screen.read_again(cx);
    screen.choose("atlas, signed in", "Sign in again", cx);
    screen.click("Sign in again: Chats without a sandbox", cx);
    let (command, _answer) = screen.asked_one(cx);
    assert!(matches!(command, Command::StartSignIn(login) if !login.sandboxed));
    assert!(screen.sees("atlas: signing in", cx));
}

#[gpui_kit::test]
fn an_account_that_uses_the_login_of_its_harness_is_not_shown_as_signed_in(
    cx: &mut TestAppContext,
) {
    let (id, account) = subscription("Personal");
    let settings = [new_network(), account].concat();
    let mut screen = Screen::open(Page::Accounts, settings, cx);
    screen.runtime.harnesses = vec![claude_code()];
    screen.tell(Update::Connected);
    assert!(screen.asked(cx).is_empty());

    let uses_harness_login = "Uses atlas's Claude Code login, sign in";
    for sandboxed in [LoginState::SignedOut, LoginState::SignedIn] {
        screen.runtime.accounts = vec![logins(id, [sandboxed, LoginState::HarnessLogin])];
        screen.read_again(cx);
        assert!(screen.sees(uses_harness_login, cx));
        assert!(!screen.sees("atlas, signed in", cx));
    }

    screen.click(uses_harness_login, cx);
    assert!(screen.sees("Chats in a sandbox: Signed in", cx));
    assert!(screen.sees(
        "Chats without a sandbox: Uses atlas's Claude Code login",
        cx
    ));
    screen.click("Sign in: Chats without a sandbox", cx);
    let (command, _answer) = screen.asked_one(cx);
    assert!(matches!(command, Command::StartSignIn(login) if !login.sandboxed));
}

#[gpui_kit::test]
fn an_account_needs_only_the_logins_that_its_machine_reports(cx: &mut TestAppContext) {
    let (id, account) = subscription("Personal");
    let settings = [new_network(), account].concat();
    let mut screen = Screen::open(Page::Accounts, settings, cx);
    let mut status = logins(id, [LoginState::SignedOut, LoginState::SignedIn]);
    status.logins.retain(|login| !login.sandboxed);
    screen.runtime.accounts = vec![status.clone()];
    screen.read_again(cx);
    screen.choose("atlas, signed in", "Sign out", cx);
    let (command, answer) = screen.asked_one(cx);
    assert!(matches!(command, Command::SignOut(login) if !login.sandboxed));
    answer.send(Ok(Reply::Done)).unwrap();

    status.logins[0].state = LoginState::SignedOut;
    screen.runtime.accounts = vec![status.clone()];
    screen.read_again(cx);
    screen.click("Sign in on atlas", cx);
    assert!(screen.sees("Sign in: Chats without a sandbox", cx));
    assert!(!screen.sees("Sign in: Chats in a sandbox", cx));
    screen.click("Done", cx);
    cx.executor().advance_clock(Duration::from_secs(1));

    status.logins.clear();
    screen.runtime.accounts = vec![status];
    screen.read_again(cx);
    assert!(!screen.sees("atlas, signed in", cx));
    assert!(screen.sees("Sign in on atlas", cx));
}

#[gpui_kit::test]
fn the_terminal_of_a_sign_in_shows_its_text_and_the_row_being_typed_in(cx: &mut TestAppContext) {
    let (_, account) = subscription("Personal");
    let settings = [new_network(), account].concat();
    let mut screen = Screen::open(Page::Accounts, settings, cx);
    cx.simulate_window_resize(screen.window, size(px(760.), px(480.)));
    screen.click("Sign in on atlas", cx);
    screen.click("Sign in: Chats in a sandbox", cx);
    let (_, _answer) = screen.asked_one(cx);
    screen.click("Use terminal instead", cx);
    let shows = |row: usize, cx: &mut TestAppContext| {
        screen.act(cx, |window, _| {
            let terminal = window.find("terminal").bounds();
            let row = window.find(("terminal-row", row)).bounds();
            row.top() >= terminal.top() && row.bottom() <= terminal.bottom()
        })
    };
    assert!(shows(0, cx));

    let output = |text: &str| screen.sign_in(SignInEvent::Output(Secret::new(text)));
    output("\x1b[?25l\x1b[17;1HChoose a sign-in\x1b[1;1H");
    assert!(shows(16, cx));
    assert!(!shows(39, cx));

    output("\x1b[?25h\x1b[40;1HKey: ");
    assert!(shows(39, cx));
    screen.scroll("terminal", 400., cx);
    assert!(!shows(39, cx));
    screen.press("a", cx);
    assert!(shows(39, cx));

    cx.simulate_window_resize(screen.window, size(px(1400.), px(1000.)));
    assert!(shows(0, cx) && shows(39, cx));
}

#[gpui_kit::test]
fn a_sign_in_that_failed_can_be_tried_again_and_ends_with_its_dialog(cx: &mut TestAppContext) {
    let (_, account) = subscription("Personal");
    let settings = [new_network(), account].concat();
    let mut screen = Screen::open(Page::Accounts, settings, cx);
    screen.click("Sign in on atlas", cx);
    screen.click("Sign in: Chats in a sandbox", cx);
    let (_, _answer) = screen.asked_one(cx);

    screen.sign_in(SignInEvent::Failed("The code has expired".to_owned()));
    assert!(screen.sees("The code has expired", cx));
    screen.click("Try again", cx);
    let (command, _answer) = screen.asked_one(cx);
    assert!(matches!(command, Command::StartSignIn(_)));

    screen.click("Cancel", cx);
    let (command, _answer) = screen.asked_one(cx);
    assert_eq!(command, Command::CancelSignIn);
}

#[gpui_kit::test]
fn a_key_is_checked_before_its_account_is_saved(cx: &mut TestAppContext) {
    let mut screen = Screen::open(Page::Accounts, new_network(), cx);
    screen.click("Add account", cx);
    screen.click("OpenRouter", cx);
    screen.click("Key", cx);
    screen.write("a-key", cx);
    screen.press("enter", cx);

    let (command, answer) = screen.asked_one(cx);
    assert!(matches!(&command, Command::CheckAccount { key, .. } if key.expose() == "a-key"));
    answer.send(refused("The key does not work")).unwrap();
    assert!(screen.sees("The key does not work", cx));

    screen.press("enter", cx);
    let (command, answer) = screen.asked_one(cx);
    assert!(matches!(command, Command::CheckAccount { .. }));
    answer.send(Ok(Reply::Done)).unwrap();
    let changes = screen.saved(cx);
    let (SettingId::Account(id), _) = changes[0] else {
        panic!("not an account");
    };
    let (command, _answer) = screen.asked_one(cx);
    let key = Some(Secret::new("a-key"));
    let account = id;
    assert_eq!(
        command,
        Command::SetSecret(SecretChange::Account { account, key })
    );
}

#[gpui_kit::test]
fn a_first_route_gets_a_model_and_can_be_used_without_a_group(cx: &mut TestAppContext) {
    let (account, saved) = subscription("Personal");
    let settings = [new_network(), saved].concat();
    let mut screen = Screen::open(Page::Routes, settings, cx);
    screen.runtime.models = vec![OfferedModel {
        model: ModelId::new("large"),
        name: "Large".to_owned(),
        context_tokens: Some(1_000_000),
        input_price: None,
        output_price: None,
        can_use_tools: Some(true),
        efforts: vec!["high".to_owned()],
        is_unconfirmed: false,
    }];
    screen.click("New route", cx);
    screen.write("Coding", cx);
    screen.press("enter", cx);

    let changes = screen.saved(cx);
    let (SettingId::Route(id), _) = changes[0] else {
        panic!("not a route");
    };
    let group: Group = read(&changes, &SettingId::Group(None));
    assert_eq!(group.default_route, Some(id));
    assert!(group.routes.contains(&id));

    screen.click("Add model", cx);
    assert!(screen.asked(cx).is_empty());
    screen.click("Large", cx);
    screen.click("Next", cx);
    screen.click("Add to route", cx);
    let changes = screen.saved(cx);
    let saved: Route = read(&changes, &SettingId::Route(id));
    assert_eq!(saved, route("Coding", vec![vec![choice(account, "large")]]));
    assert!(screen.sees("claude, Large, Personal", cx));
}

#[gpui_kit::test]
fn a_refused_change_is_taken_back_and_can_be_tried_again(cx: &mut TestAppContext) {
    let id = RouteId::generate();
    let coding = set(SettingId::Route(id), &route("Coding", Vec::new()));
    let settings = [new_network(), vec![coding]].concat();
    let mut screen = Screen::open(Page::Routes, settings, cx);
    screen.click("New route", cx);
    screen.write("Writing", cx);
    screen.press("enter", cx);
    assert!(screen.sees("Writing", cx));

    let (first, answer) = screen.asked_one(cx);
    answer.send(refused("Another change came first")).unwrap();
    assert!(!screen.sees("Writing", cx));
    cx.executor().advance_clock(Duration::from_secs(1));
    screen.click("Try again", cx);

    let (second, _answer) = screen.asked_one(cx);
    assert_eq!(first, second);
    assert!(screen.sees("Writing", cx));
}

#[gpui_kit::test]
fn a_model_that_is_no_longer_offered_is_named(cx: &mut TestAppContext) {
    let (account, saved) = subscription("Personal");
    let id = RouteId::generate();
    let gone = choice(account, "old");
    let coding = route("Coding", vec![vec![gone.clone()]]);
    let settings = [
        new_network(),
        saved,
        vec![set(SettingId::Route(id), &coding)],
    ]
    .concat();
    let mut screen = Screen::open(Page::Routes, settings, cx);
    screen.runtime.routes = vec![RouteStatus {
        route: id,
        choices: vec![ChoiceStatus {
            choice: gone,
            state: ChoiceState::NoLongerOffered,
            sandboxed: None,
        }],
    }];
    screen.tell(Update::Message(FromServer::NetworkChanged));
    screen.asked(cx);

    assert!(screen.sees("Personal no longer offers old. This route skips it.", cx));
}

#[gpui_kit::test]
fn a_machine_that_may_not_change_settings_only_shows_them(cx: &mut TestAppContext) {
    let machine = |name: &str, can_change_settings: bool| Machine {
        name: name.to_owned(),
        role: Role::Worker,
        can_change_settings,
        vnc: false,
    };
    let orion = SettingId::Machine(MachineId::new("orion-id"));
    let settings = vec![
        set(SettingId::Machine(atlas()), &machine("atlas", false)),
        set(orion, &machine("orion", true)),
        set(SettingId::Group(None), &no_group()),
    ];
    let screen = Screen::open(Page::Accounts, settings, cx);

    let warning = "Settings can't be changed from atlas. Use orion.";
    assert!(screen.sees(warning, cx));
    assert!(!screen.sees("Add account", cx));
}

#[gpui_kit::test]
fn settings_stay_readable_while_runtime_is_gone(cx: &mut TestAppContext) {
    let (_, account) = subscription("Personal");
    let settings = [new_network(), account].concat();
    let mut screen = Screen::open(Page::Accounts, settings, cx);
    screen.tell(Update::Disconnected(Lost {
        reason: "The connection to Mycelium Runtime was lost".to_owned(),
        remedy: Some(Remedy::Start),
    }));

    assert!(screen.sees("Personal, claude", cx));
    screen.click("Start Runtime", cx);
    let request = screen.runtime.requests.try_recv().unwrap();
    assert!(matches!(request, Request::StartRuntime));
}

#[gpui_kit::test]
fn a_runtime_that_does_not_run_can_be_started(cx: &mut TestAppContext) {
    let (connection, mut requests) = Connection::new();
    let (updates, received) = mpsc::unbounded_channel();
    cx.update(gpui_kit::init);
    let folder = tempfile::tempdir().unwrap();
    let look = folder.path().join("appearance.json");
    cx.update(|cx| ui_appearance::init(look, theme::SIZES, cx));
    let network = cx.new(|cx| Network::new(connection, received, cx));
    let window = cx.open_window(size(px(1120.), px(720.)), |window, cx| {
        let view = cx.new(|cx| SettingsWindow::new(network, Page::Accounts, window, cx));
        Root::new(view, window, cx)
    });
    let lost = Lost {
        reason: "Mycelium Runtime could not start".to_owned(),
        remedy: Some(Remedy::Start),
    };
    updates.send(Update::Disconnected(lost)).unwrap();
    cx.run_until_parked();

    cx.update_window(window.into(), |_, window, cx| {
        window.render_frame(cx);
        let place = window.find_by_label("Start Runtime").bounds().center();
        window.drag(place, place, cx);
    })
    .unwrap();
    assert!(matches!(
        requests.try_recv().unwrap(),
        Request::StartRuntime
    ));
}

#[gpui_kit::test]
fn a_change_that_no_longer_makes_sense_does_not_repeat_the_one_before_it(cx: &mut TestAppContext) {
    let (connection, mut requests) = Connection::new();
    let (_updates, received) = mpsc::unbounded_channel();
    let network = cx.new(|cx| Network::new(connection, received, cx));
    network.update(cx, |network, cx| {
        network.save(|_| Some(new_network()), cx);
        network.save(|_| None, cx);
    });

    let Ok(Request::Command { command, .. }) = requests.try_recv() else {
        panic!("nothing is saved");
    };
    let changes = new_network();
    assert_eq!(
        command,
        Command::ChangeSettings {
            changes,
            based_on: new_network()
                .into_iter()
                .map(|(id, _)| (id, None))
                .collect(),
        }
    );
    assert!(requests.try_recv().is_err());
}

#[gpui_kit::test]
fn changes_are_saved_one_after_the_other_on_what_the_settings_are_by_then(cx: &mut TestAppContext) {
    let (id, account) = subscription("Personal");
    let settings = [new_network(), account].concat();
    let mut screen = Screen::open(Page::Accounts, settings, cx);
    for name in ["First", "Second"] {
        let shown = if name == "First" { "Personal" } else { "First" };
        screen.click(&format!("More for {shown}, claude"), cx);
        screen.click("Rename", cx);
        screen.press("ctrl-a", cx);
        screen.write(name, cx);
        screen.press("enter", cx);
        cx.executor().advance_clock(Duration::from_secs(1));
    }

    assert!(screen.sees("Second, claude", cx));
    for name in ["First", "Second"] {
        let account: Account = read(&screen.saved(cx), &SettingId::Account(id));
        assert_eq!(account.name, name);
    }

    assert!(screen.asked(cx).is_empty());
}

#[gpui_kit::test]
fn a_form_saves_nothing_over_the_change_of_somebody_else(cx: &mut TestAppContext) {
    let (account, saved) = subscription("Personal");
    let id = SettingId::Route(RouteId::generate());
    let before = set(id.clone(), &route("Coding", Vec::new()));
    let settings = [new_network(), saved, vec![before]].concat();
    let mut screen = Screen::open(Page::Routes, settings, cx);
    screen.click("More for Coding", cx);
    screen.click("Rename", cx);
    screen.press("ctrl-a", cx);
    screen.write("Writing", cx);

    let steps = vec![vec![choice(account, "large")]];
    screen.change_elsewhere(id.clone(), &route("Coding", steps.clone()));
    screen.read_again(cx);
    screen.press("enter", cx);
    screen.refuse_changed(cx);
    assert!(screen.sees(CHANGED_ELSEWHERE, cx));

    screen.press("enter", cx);
    assert!(screen.asked(cx).is_empty(), "the person decides first");
    screen.click("Load the new values", cx);
    cx.executor().advance_clock(Duration::from_secs(1));
    assert!(!screen.sees(CHANGED_ELSEWHERE, cx));
    screen.press("ctrl-a", cx);
    screen.write("Writing", cx);
    screen.press("enter", cx);
    let saved: Route = read(&screen.saved(cx), &id);
    assert_eq!(saved, route("Writing", steps));
}

#[gpui_kit::test]
fn a_group_form_starts_from_the_settings_and_not_from_an_open_menu(cx: &mut TestAppContext) {
    let id = SettingId::Group(Some(GroupId::generate()));
    let mut group = Group {
        name: "Personal".to_owned(),
        colour: "blue".to_owned(),
        ..no_group()
    };
    let personal = set(id.clone(), &group);
    let settings = [new_network(), vec![personal]].concat();
    let mut screen = Screen::open(Page::Groups, settings, cx);
    screen.click_link("Personal", cx);
    screen.click("More for Personal", cx);
    group.colour = "green".to_owned();
    screen.change_elsewhere(id.clone(), &group);
    screen.read_again(cx);

    screen.click("Change name and icon", cx);
    screen.press("ctrl-a", cx);
    screen.write("Home", cx);
    screen.press("enter", cx);
    let saved: Group = read(&screen.saved(cx), &id);
    assert_eq!(
        (saved.name.as_str(), saved.colour.as_str()),
        ("Home", "green")
    );
}

#[gpui_kit::test]
fn a_form_says_that_somebody_else_deleted_what_it_changes(cx: &mut TestAppContext) {
    let id = SettingId::Route(RouteId::generate());
    let coding = set(id.clone(), &route("Coding", Vec::new()));
    let settings = [new_network(), vec![coding]].concat();
    let mut screen = Screen::open(Page::Routes, settings, cx);
    screen.click("More for Coding", cx);
    screen.click("Rename", cx);
    screen.runtime.settings.remove(&id);
    screen.read_again(cx);
    screen.press("enter", cx);
    assert!(screen.asked(cx).is_empty());
    cx.executor().advance_clock(Duration::from_secs(1));

    let notices =
        |cx: &mut TestAppContext| screen.act(cx, |window, cx| window.notifications(cx).len());
    assert_eq!(notices(cx), 0);
    screen.click("Load the new values", cx);
    assert_eq!(notices(cx), 1);
    cx.executor().advance_clock(Duration::from_secs(1));
    assert!(!screen.sees("Load the new values", cx));
}

#[gpui_kit::test]
fn a_route_fits_the_smallest_window(cx: &mut TestAppContext) {
    let smallest = size(px(760.), px(480.));
    let (personal, saved) = subscription("Personal");
    let everyday = route("Everyday", vec![vec![choice(personal, "opus")]]);
    let everyday = set(SettingId::Route(RouteId::generate()), &everyday);
    let settings = [new_network(), saved, vec![everyday]].concat();
    let screen = Screen::open(Page::Routes, settings, cx);
    cx.simulate_window_resize(screen.window, smallest);

    let menu = screen.act(cx, |window, _| {
        window.find_by_label("More for claude, Personal").bounds()
    });
    assert!(menu.right() <= smallest.width);
}

#[gpui_kit::test]
fn a_menu_of_steps_that_are_gone_changes_nothing(cx: &mut TestAppContext) {
    let (account, saved) = subscription("Personal");
    let id = SettingId::Route(RouteId::generate());
    let steps = vec![
        vec![choice(account, "large")],
        vec![choice(account, "small")],
    ];
    let before = set(id.clone(), &route("Coding", steps.clone()));
    let settings = [new_network(), saved, vec![before]].concat();
    let mut screen = Screen::open(Page::Routes, settings, cx);
    screen.act(cx, |window, cx| {
        let menus = window.find_all_by_label("More for claude, Personal");
        let place = menus[0].bounds().center();
        window.drag(place, place, cx);
    });
    assert!(screen.sees("Move down", cx));

    let (_, changed) = set(id.clone(), &route("Coding", steps[..1].to_vec()));
    screen.runtime.settings.insert(id, changed.unwrap());
    screen.tell(Update::Message(FromServer::NetworkChanged));
    assert!(screen.asked(cx).is_empty());
    screen.click("Move down", cx);

    assert!(screen.asked(cx).is_empty());
}

#[gpui_kit::test]
fn a_key_does_not_stay_when_another_provider_is_chosen(cx: &mut TestAppContext) {
    let mut screen = Screen::open(Page::Accounts, new_network(), cx);
    screen.click("Add account", cx);
    screen.click("OpenRouter", cx);
    screen.click("Key", cx);
    screen.write("a-key", cx);
    screen.click("Back", cx);
    screen.click("SubQ", cx);
    screen.press("enter", cx);

    assert!(screen.sees("Enter the key", cx));
    assert!(screen.asked(cx).is_empty());
}

#[gpui_kit::test]
fn an_account_is_not_added_once_its_dialog_was_cancelled(cx: &mut TestAppContext) {
    let mut screen = Screen::open(Page::Accounts, new_network(), cx);
    screen.click("Add account", cx);
    screen.click("OpenRouter", cx);
    screen.click("Key", cx);
    screen.write("a-key", cx);
    screen.press("enter", cx);
    let (command, answer) = screen.asked_one(cx);
    assert!(matches!(command, Command::CheckAccount { .. }));

    screen.click("Cancel", cx);
    let _ = answer.send(Ok(Reply::Done));
    assert!(screen.asked(cx).is_empty());
}

#[gpui_kit::test]
fn the_sign_in_that_another_app_asks_for_opens_once_runtime_is_there(cx: &mut TestAppContext) {
    let login = Login {
        machine: None,
        harness: HarnessId::new("claude"),
        account: None,
        sandboxed: true,
    };
    let argument = serde_json::to_string(&login).unwrap();
    let start = Start::from_arguments(&["sign-in".to_owned(), argument]).unwrap();

    let mut screen = Screen::open(Page::Accounts, Vec::new(), cx);
    let view = screen.view.clone();
    screen.act(cx, |window, cx| {
        view.update(cx, |view, cx| view.show(start, window, cx));
    });
    assert!(screen.asked(cx).is_empty());

    screen.runtime.harnesses = vec![claude_code()];
    screen.tell(Update::Connected);
    let (command, _answer) = screen.asked_one(cx);
    assert_eq!(command, Command::StartSignIn(login));
}

#[test]
fn an_unknown_page_is_refused_with_those_there_are() {
    let error = Start::from_arguments(&["nowhere".to_owned()]).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("accounts, groups, policies, routes")
    );
}

#[gpui_kit::test]
fn a_dialog_with_pictures_in_its_title_is_named_in_words(cx: &mut TestAppContext) {
    let (_, account) = subscription("Personal");
    let settings = [new_network(), account].concat();
    let screen = Screen::open(Page::Accounts, settings, cx);

    VisualTestContext::from_window(screen.window, cx).simulate_accessibility_activation();
    screen.click("Sign in on atlas", cx);

    let tree = screen.act(cx, |window, _| window.debug_a11y_tree_json());
    let tree: Value = serde_json::from_str(&tree.unwrap()).unwrap();
    let nodes = &tree["nodes"];
    let mut all = nodes.as_object().unwrap().values();
    let dialog = all.find(|node| node["aria"]["role"] == "Dialog").unwrap();
    assert_eq!(dialog["aria"]["label"], "claude on atlas");
}

/// The page of a group called Personal.
fn personal(cx: &mut TestAppContext) -> Screen {
    let id = SettingId::Group(Some(GroupId::generate()));
    let group = Group {
        name: "Personal".to_owned(),
        colour: "blue".to_owned(),
        ..no_group()
    };
    let settings = [new_network(), vec![set(id, &group)]].concat();
    let screen = Screen::open(Page::Groups, settings, cx);
    screen.click_link("Personal", cx);
    screen
}

#[gpui_kit::test]
fn a_form_starts_in_its_first_field(cx: &mut TestAppContext) {
    let screen = personal(cx);
    screen.click("More for Personal", cx);
    screen.click("Change name and icon", cx);

    let focused = screen.act(cx, |window, _| window.find_by_label("Name").focused());
    assert_eq!(focused, Some(true));
}

#[gpui_kit::test]
fn escape_leaves_a_form_without_saving(cx: &mut TestAppContext) {
    let mut screen = personal(cx);
    screen.click("More for Personal", cx);
    screen.click("Change name and icon", cx);
    screen.press("ctrl-a", cx);
    screen.write("Home", cx);

    screen.press("escape", cx);
    assert!(screen.asked(cx).is_empty());
    assert!(!screen.act(cx, |window, cx| window.has_active_dialog(cx)));
}

#[gpui_kit::test]
fn a_question_starts_on_cancel_before_what_it_asks(cx: &mut TestAppContext) {
    let mut screen = personal(cx);
    screen.click("More for Personal", cx);
    screen.click("Delete", cx);

    let (cancel, accept) = screen.act(cx, |window, _| {
        (window.find("cancel").bounds(), window.find("ok").bounds())
    });
    assert!(cancel.right() <= accept.left());
    assert_eq!(
        screen.act(cx, |window, _| window.find("cancel").focused()),
        Some(true)
    );

    screen.press("escape", cx);
    assert!(screen.asked(cx).is_empty());
}
