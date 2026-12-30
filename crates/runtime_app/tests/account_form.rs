#![allow(clippy::unwrap_used)]

mod screen;

use gpui_kit::TestAppContext;
use runtime_app::window::Page;
use runtime_protocol::{
    id::HarnessId,
    settings::{Account, AccountKind, SettingId},
};
use screen::{Screen, new_network, read};

#[gpui_kit::test]
fn a_subscription_is_offered_for_each_agent_that_signs_in_to_one(cx: &mut TestAppContext) {
    let screen = Screen::open(Page::Accounts, new_network(), cx);

    screen.click("Add account", cx);

    for agent in ["Claude Code", "Codex", "Mistral Vibe"] {
        assert!(screen.sees(agent, cx), "{agent}");
    }

    assert!(!screen.sees("OpenCode", cx));
}

#[gpui_kit::test]
fn a_chosen_subscription_has_the_name_and_harness_of_its_agent(cx: &mut TestAppContext) {
    let mut screen = Screen::open(Page::Accounts, new_network(), cx);
    screen.click("Add account", cx);

    screen.click("Mistral Vibe", cx);
    screen.click("Sign in", cx);

    let changes = screen.saved(cx);
    let (id, _) = &changes[0];
    let SettingId::Account(_) = id else {
        panic!("not an account: {id:?}");
    };
    let account: Account = read(&changes, id);
    assert_eq!(account.name, "Mistral Vibe");
    let harness = HarnessId::new("vibe");
    assert_eq!(account.kind, AccountKind::Subscription { harness });
}
