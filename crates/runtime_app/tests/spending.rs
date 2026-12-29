#![allow(clippy::unwrap_used)]

mod screen;

use gpui_kit::{Role, TestAppContext, VisualTestContext, px, size, test::TestQueryExt};
use runtime_app::{network::set, widgets::now, window::Page};
use runtime_protocol::{
    account::{AccountStatus, Spending},
    id::{AccountId, Timestamp},
    settings::{Account, AccountKind, ApiFormat, SettingId},
};
use screen::{Screen, new_network};
use ui_appearance::{Times, times::moment};

const FIRST_OF_JUNE: Timestamp = Timestamp(1_748_736_000_000);

fn with_key(status: impl FnOnce(&mut AccountStatus), cx: &mut TestAppContext) -> Screen {
    let id = AccountId::generate();
    let account = Account {
        name: "Willow".to_owned(),
        kind: AccountKind::ApiKey {
            address: "https://api.example.com/v1".to_owned(),
            formats: [ApiFormat::OpenaiChatCompletions].into(),
        },
    };
    let mut settings = new_network();
    settings.push(set(SettingId::Account(id), &account));
    let mut screen = Screen::open(Page::Accounts, settings, cx);
    let mut known = AccountStatus {
        account: id,
        logins: Vec::new(),
        key_works: Some(true),
        usage: Vec::new(),
        usage_read_at: None,
        spending: None,
        credits_left: None,
    };
    status(&mut known);
    screen.runtime.accounts = vec![known];
    screen.read_again(cx);
    screen
}

#[gpui_kit::test]
fn a_key_with_a_limit_shows_how_much_of_it_is_used(cx: &mut TestAppContext) {
    let spending = Spending::OfLimit {
        used: 14_200_000,
        limit: 50_000_000,
        resets_at: Some(FIRST_OF_JUNE),
    };
    let screen = with_key(|status| status.spending = Some(spending), cx);
    assert!(screen.sees("Key works", cx));
    let days_ago = moment(FIRST_OF_JUNE.0, &now(), Times::Relative);
    let told = format!("Used of the key's limit, reset {days_ago}: $14.20 of $50.00");
    assert!(screen.sees(&told, cx));

    cx.update(|cx| ui_appearance::change(cx, |chosen| chosen.times = Times::Absolute));
    let told = "Used of the key's limit, reset Sun 1 Jun 00:00 UTC: $14.20 of $50.00";
    assert!(screen.sees(told, cx));
}

#[gpui_kit::test]
fn a_key_without_a_limit_shows_what_went_through_runtime(cx: &mut TestAppContext) {
    let spending = Spending::ThroughRuntime {
        used: 3_120_000,
        since: FIRST_OF_JUNE,
    };
    let screen = with_key(|status| status.spending = Some(spending), cx);
    let told = "Spent through Runtime since Sun 1 Jun 00:00 UTC: $3.12";
    assert!(screen.sees(told, cx));
}

#[gpui_kit::test]
fn credits_are_above_what_is_used_and_only_there_if_known(cx: &mut TestAppContext) {
    let told = "Used of the key's limit: $14.20 of $50.00";
    let spending = Spending::OfLimit {
        used: 14_200_000,
        limit: 50_000_000,
        resets_at: None,
    };
    let mut screen = with_key(
        |status| {
            status.spending = Some(spending);
            status.credits_left = Some(36_400_000);
        },
        cx,
    );
    let [credits, used] = screen.act(cx, |window, _| {
        ["Credits left: $36.40", told].map(|label| window.find_by_label(label).bounds())
    });
    assert!(credits.bottom() <= used.top());

    screen.runtime.accounts[0].credits_left = None;
    screen.read_again(cx);
    assert!(screen.sees(told, cx) && screen.sees("Key works", cx));
    let page = screen.act(cx, |window, _| {
        let elements = window.elements().into_iter();
        let labels = elements.filter_map(|element| element.label().map(str::to_owned));
        labels.collect::<Vec<_>>()
    });
    assert!(page.iter().all(|label| !label.starts_with("Credits left")));
}

#[gpui_kit::test]
fn a_rejected_key_is_named_and_an_unknown_amount_is_not_guessed(cx: &mut TestAppContext) {
    let screen = with_key(|status| status.key_works = Some(false), cx);
    assert!(screen.sees("Key rejected", cx));
    let page = screen.act(cx, |window, _| window.debug_a11y_tree_json());
    assert!(page.is_none_or(|page| !page.contains('$')));
}

#[gpui_kit::test]
fn every_card_fits_in_the_window_at_any_width(cx: &mut TestAppContext) {
    let accounts = ["Atlas", "Orion", "Willow"].map(|name| {
        let account = Account {
            name: name.to_owned(),
            kind: AccountKind::ApiKey {
                address: "https://a-very-long-address.example.com/openai/v1".to_owned(),
                formats: [ApiFormat::OpenaiChatCompletions].into(),
            },
        };
        set(SettingId::Account(AccountId::generate()), &account)
    });
    let settings = new_network().into_iter().chain(accounts).collect();
    let screen = Screen::open(Page::Accounts, settings, cx);
    for (width, beside_each_other) in [(px(360.), 1), (px(760.), 1), (px(1280.), 2)] {
        let window = VisualTestContext::from_window(screen.window, cx);
        window.simulate_resize(size(width, px(800.)));
        let cards = screen.act(cx, |window, _| window.find_all_by_role(Role::Group));
        let cards: Vec<_> = cards.iter().map(|card| card.bounds()).collect();
        assert_eq!(cards.len(), 3, "{width}");
        assert!(cards.iter().all(|card| card.right() <= width), "{width}");
        let first_row = cards.iter().filter(|card| card.top() == cards[0].top());
        assert_eq!(first_row.count(), beside_each_other, "{width}");
    }
}
