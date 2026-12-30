#![allow(clippy::unwrap_used)]

mod screen;

use std::time::Duration;

use gpui_kit::{
    Role, TestAppContext, VisualTestContext,
    component::WindowExt,
    px, size,
    test::{TestQueryExt, TestWindowExt},
};
use runtime_app::{network::set, widgets::now, window::Page};
use runtime_protocol::{
    account::{AccountStatus, MonthSpending, Spending},
    id::{AccountId, Timestamp},
    settings::{Account, AccountKind, ApiFormat, SettingId},
};
use screen::{CHANGED_ELSEWHERE, Screen, new_network, read};
use ui_appearance::{Times, times::moment};

const FIRST_OF_MAY: Timestamp = Timestamp(1_746_057_600_000);
const FIRST_OF_JUNE: Timestamp = Timestamp(1_748_736_000_000);

const MENU: &str = "More for Willow, https://api.example.com/v1";
const SET_LIMIT: &str = "Set a spending limit";
const AMOUNT: &str = "Dollars a month, UTC";

fn keyed(name: &str, monthly_limit: Option<u64>) -> Account {
    Account {
        name: name.to_owned(),
        kind: AccountKind::ApiKey {
            address: "https://api.example.com/v1".to_owned(),
            formats: [ApiFormat::OpenaiChatCompletions].into(),
        },
        monthly_limit,
    }
}

fn with_key(status: impl FnOnce(&mut AccountStatus), cx: &mut TestAppContext) -> Screen {
    with_limit(None, status, cx).0
}

fn with_limit(
    limit: Option<u64>,
    status: impl FnOnce(&mut AccountStatus),
    cx: &mut TestAppContext,
) -> (Screen, SettingId) {
    let account = AccountId::generate();
    let id = SettingId::Account(account);
    let mut settings = new_network();
    settings.push(set(id.clone(), &keyed("Willow", limit)));
    let mut screen = Screen::open(Page::Accounts, settings, cx);
    let mut known = AccountStatus {
        account,
        logins: Vec::new(),
        key_works: Some(true),
        usage: Vec::new(),
        usage_read_at: None,
        spending: None,
        credits_left: None,
        through_runtime: None,
    };
    status(&mut known);
    screen.runtime.accounts = vec![known];
    screen.read_again(cx);
    (screen, id)
}

/// So far in a month whose limit counted until the first of June.
fn month(used: u64) -> Option<MonthSpending> {
    Some(MonthSpending {
        used,
        since: FIRST_OF_MAY,
        resets_at: FIRST_OF_JUNE,
    })
}

fn labels(screen: &Screen, cx: &mut TestAppContext) -> Vec<String> {
    screen.act(cx, |window, _| {
        let elements = window.elements().into_iter();
        let labels = elements.filter_map(|element| element.label().map(str::to_owned));
        labels.collect()
    })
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
    let status = |status: &mut AccountStatus| {
        status.through_runtime = month(3_120_000);
        status.spending = Some(Spending::ThroughRuntime {
            used: 3_120_000,
            since: FIRST_OF_MAY,
        });
    };
    let screen = with_key(status, cx);
    let told = "Spent through Runtime since Thu 1 May 00:00 UTC: $3.12";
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
    assert!(
        labels(&screen, cx)
            .iter()
            .all(|label| !label.starts_with("Credits left"))
    );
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
            monthly_limit: None,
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

#[gpui_kit::test]
fn a_limit_shows_how_much_of_it_is_spent(cx: &mut TestAppContext) {
    let status = |status: &mut AccountStatus| status.through_runtime = month(8_200_000);
    let (screen, _) = with_limit(Some(25_000_000), status, cx);
    cx.update(|cx| ui_appearance::change(cx, |chosen| chosen.times = Times::Absolute));
    let told = "Spent through Runtime, limit reset Sun 1 Jun 00:00 UTC: $8.20 of $25.00";
    assert!(screen.sees(told, cx));
    assert!(screen.sees("Key works", cx));
    assert!(!screen.sees("Limit reached, not used until it resets", cx));
}

#[gpui_kit::test]
fn an_account_at_its_limit_says_so_instead_of_that_its_key_works(cx: &mut TestAppContext) {
    let reached = "Limit reached, not used until it resets";
    let status = |status: &mut AccountStatus| status.through_runtime = month(25_000_000);
    let (mut screen, _) = with_limit(Some(25_000_000), status, cx);
    assert!(screen.sees(reached, cx));
    assert!(!screen.sees("Key works", cx));

    screen.runtime.accounts[0].key_works = Some(false);
    screen.read_again(cx);
    assert!(screen.sees(reached, cx) && screen.sees("Key rejected", cx));
}

#[gpui_kit::test]
fn a_limit_stands_beside_the_one_that_the_provider_has_for_the_key(cx: &mut TestAppContext) {
    let status = |status: &mut AccountStatus| {
        status.through_runtime = month(8_200_000);
        status.spending = Some(Spending::OfLimit {
            used: 14_200_000,
            limit: 50_000_000,
            resets_at: None,
        });
    };
    let of_key = "Used of the key's limit: $14.20 of $50.00";
    let starts = |screen: &Screen, start: &str, cx: &mut TestAppContext| {
        let labels = labels(screen, cx);
        labels.iter().any(|label| label.starts_with(start))
    };
    let (screen, _) = with_limit(Some(25_000_000), status, cx);
    assert!(screen.sees(of_key, cx));
    assert!(starts(&screen, "Spent through Runtime, limit", cx));

    let (screen, _) = with_limit(None, status, cx);
    assert!(screen.sees(of_key, cx));
    assert!(!starts(&screen, "Spent through Runtime", cx));
}

#[gpui_kit::test]
fn a_limit_is_set_changed_and_removed(cx: &mut TestAppContext) {
    let status = |status: &mut AccountStatus| status.through_runtime = month(840_000);
    let (mut screen, id) = with_limit(None, status, cx);
    screen.choose(MENU, SET_LIMIT, cx);
    assert!(screen.sees("Spending limit for Willow", cx));
    assert!(!screen.sees("Remove limit", cx));
    screen.write("25", cx);
    screen.press("enter", cx);
    let saved: Account = read(&screen.saved(cx), &id);
    assert_eq!(saved, keyed("Willow", Some(25_000_000)));
    cx.executor().advance_clock(Duration::from_secs(1));

    screen.choose(MENU, SET_LIMIT, cx);
    screen.press("ctrl-a", cx);
    screen.write("30.50", cx);
    screen.click("Save", cx);
    let saved: Account = read(&screen.saved(cx), &id);
    assert_eq!(saved.monthly_limit, Some(30_500_000));
    cx.executor().advance_clock(Duration::from_secs(1));

    screen.choose(MENU, SET_LIMIT, cx);
    screen.click("Remove limit", cx);
    let saved: Account = read(&screen.saved(cx), &id);
    assert_eq!(saved, keyed("Willow", None));
}

#[gpui_kit::test]
fn what_is_not_an_amount_is_named_under_the_field(cx: &mut TestAppContext) {
    let status = |status: &mut AccountStatus| status.through_runtime = month(0);
    let (mut screen, _) = with_limit(None, status, cx);
    screen.choose(MENU, SET_LIMIT, cx);
    for text in ["", "0", "ten"] {
        screen.press("ctrl-a", cx);
        screen.write(text, cx);
        screen.press("enter", cx);
        assert!(screen.sees("Enter an amount above 0, such as 25 or 25.50", cx));
        assert!(screen.asked(cx).is_empty(), "{text}");
    }
}

#[gpui_kit::test]
fn a_limit_is_offered_only_where_the_provider_gives_prices(cx: &mut TestAppContext) {
    let screen = with_key(|_| {}, cx);
    screen.click(MENU, cx);
    assert!(screen.sees("Replace key", cx));
    assert!(!screen.sees(SET_LIMIT, cx));

    let (screen, _) = with_limit(Some(25_000_000), |_| {}, cx);
    screen.click(MENU, cx);
    assert!(screen.sees(SET_LIMIT, cx), "it can still be removed");
}

#[gpui_kit::test]
fn the_dialog_starts_from_the_account_it_is_opened_for(cx: &mut TestAppContext) {
    let accounts = [("Atlas", 25_000_000), ("Orion", 40_000_000)];
    let accounts = accounts.map(|(name, limit)| {
        let account = keyed(name, Some(limit));
        set(SettingId::Account(AccountId::generate()), &account)
    });
    let settings = new_network().into_iter().chain(accounts).collect();
    let mut screen = Screen::open(Page::Accounts, settings, cx);
    let amount = |screen: &Screen, cx: &mut TestAppContext| {
        screen.act(cx, |window, _| {
            let field = window.find_by_label(AMOUNT);
            field.value().map(str::to_owned)
        })
    };
    let open = |screen: &Screen, name: &str, cx: &mut TestAppContext| {
        let menu = format!("More for {name}, https://api.example.com/v1");
        screen.choose(&menu, SET_LIMIT, cx);
    };
    open(&screen, "Atlas", cx);
    assert_eq!(amount(&screen, cx).as_deref(), Some("25.00"));
    screen.press("ctrl-a", cx);
    screen.write("99", cx);
    screen.press("escape", cx);
    cx.executor().advance_clock(Duration::from_secs(1));

    for (name, shown) in [("Orion", "40.00"), ("Atlas", "25.00")] {
        open(&screen, name, cx);
        assert_eq!(amount(&screen, cx).as_deref(), Some(shown), "{name}");
        screen.press("escape", cx);
        cx.executor().advance_clock(Duration::from_secs(1));
    }

    assert!(screen.asked(cx).is_empty());
}

#[gpui_kit::test]
fn a_limit_is_not_saved_over_the_change_of_somebody_else(cx: &mut TestAppContext) {
    let status = |status: &mut AccountStatus| status.through_runtime = month(840_000);
    let (mut screen, id) = with_limit(Some(25_000_000), status, cx);
    screen.choose(MENU, SET_LIMIT, cx);
    screen.press("ctrl-a", cx);
    screen.write("30", cx);
    screen.change_elsewhere(id.clone(), &keyed("Willow", Some(10_000_000)));
    screen.read_again(cx);
    screen.press("enter", cx);
    screen.refuse_changed(cx);
    assert!(screen.sees(CHANGED_ELSEWHERE, cx));
    assert!(!screen.sees("Remove limit", cx));

    screen.click("Load the new values", cx);
    cx.executor().advance_clock(Duration::from_secs(1));
    screen.click("Remove limit", cx);
    let saved: Account = read(&screen.saved(cx), &id);
    assert_eq!(saved.monthly_limit, None);
}

#[gpui_kit::test]
fn the_dialog_fits_and_keeps_its_buttons_in_one_row(cx: &mut TestAppContext) {
    let status = |status: &mut AccountStatus| status.through_runtime = month(840_000);
    let (screen, _) = with_limit(Some(25_000_000), status, cx);
    screen.choose(MENU, SET_LIMIT, cx);
    for width in [px(760.), px(1280.)] {
        cx.simulate_window_resize(screen.window, size(width, px(800.)));
        let (surface, [remove, cancel, save]) = screen.act(cx, |window, cx| {
            assert!(window.has_active_dialog(cx));
            let buttons = ["Remove limit", "Cancel", "Save"];
            let buttons = buttons.map(|label| window.find_by_label(label).bounds());
            (window.find("surface").bounds(), buttons)
        });
        assert!(
            surface.left() >= px(0.) && surface.right() <= width,
            "{width}"
        );
        assert!(remove.top() == save.top() && cancel.top() == save.top());
        assert!(remove.left() > surface.left() && save.right() < surface.right());
        assert!(remove.right() < cancel.left() && cancel.right() < save.left());
    }
}
