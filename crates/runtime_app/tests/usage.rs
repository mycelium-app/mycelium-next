#![allow(clippy::unwrap_used)]

mod screen;

use gpui_kit::TestAppContext;
use runtime_app::window::Page;
use runtime_client::Update;
use runtime_protocol::{
    account::AccountStatus,
    command::{HarnessState, HarnessSummary, ModelSummary},
    id::{HarnessId, ModelId},
    settings::Percent,
    usage::UsageWindow,
};
use screen::{Screen, new_network, subscription};

const MINUTE: u64 = 60_000;
const HOUR: u64 = 60 * MINUTE;
const DAY: u64 = 24 * HOUR;

fn window(length_ms: Option<u64>, model: Option<&str>) -> UsageWindow {
    UsageWindow {
        name: "plan/raw_name".to_owned(),
        label: None,
        length_ms,
        model: model.map(ModelId::new),
        used: Percent::whole(40),
        resets_at: None,
    }
}

/// The accounts page, with one account that has this usage.
fn with_usage(usage: Vec<UsageWindow>, cx: &mut TestAppContext) -> Screen {
    let (account, saved) = subscription("Willow");
    let settings = [new_network(), saved].concat();
    let mut screen = Screen::open(Page::Accounts, settings, cx);
    screen.runtime.accounts = vec![AccountStatus {
        account,
        logins: Vec::new(),
        key_works: None,
        usage,
        usage_read_at: None,
        spending: None,
        credits_left: None,
        through_runtime: None,
    }];
    screen.read_again(cx);
    screen
}

/// The harness has these models from now on, by ID and name.
fn offer(screen: &mut Screen, models: &[(&str, &str)], cx: &mut TestAppContext) {
    let models = models.iter().map(|(model, name)| ModelSummary {
        model: ModelId::new(*model),
        name: (*name).to_owned(),
    });
    screen.runtime.harnesses = vec![HarnessSummary {
        harness: HarnessId::new("claude"),
        account: None,
        sandboxed: true,
        name: "Claude Code".to_owned(),
        state: HarnessState::Ready,
        takes_images: true,
        models: models.collect(),
    }];
    screen.tell(Update::Connected);
    assert!(screen.asked(cx).is_empty());
}

#[gpui_kit::test]
fn a_limit_is_named_by_its_length(cx: &mut TestAppContext) {
    let lengths = [
        (Some(5 * HOUR), "5-hour limit: 40%"),
        (Some(7 * DAY), "Weekly limit: 40%"),
        (Some(DAY), "Daily limit: 40%"),
        (Some(30 * DAY), "30-day limit: 40%"),
        (Some(90 * MINUTE), "90-minute limit: 40%"),
        (None, "Usage limit: 40%"),
    ];
    let usage = lengths.iter().map(|(length, _)| window(*length, None));
    let screen = with_usage(usage.collect(), cx);
    for (_, name) in lengths {
        assert!(screen.sees(name, cx), "{name}");
    }
}

#[gpui_kit::test]
fn a_limit_for_one_model_has_the_name_people_know_it_by(cx: &mut TestAppContext) {
    let cases = [
        ("the same ID", vec![("fable", "Fable 5.2")]),
        (
            "a short form of it",
            vec![
                ("claude-fable-5-2[1m]", "Fable 5.2"),
                ("claude-opus-5-6", "Opus 5.6"),
            ],
        ),
    ];
    let mut screen = with_usage(vec![window(Some(7 * DAY), Some("fable"))], cx);
    for (case, offered) in cases {
        offer(&mut screen, &offered, cx);
        let name = "Weekly limit for Fable 5.2: 40%";
        assert!(screen.sees(name, cx), "{case}");
    }
}

#[gpui_kit::test]
fn a_model_without_one_clear_name_is_not_shown_by_its_id(cx: &mut TestAppContext) {
    let cases = [
        ("no list names it", vec![("opus", "Opus 5.6")]),
        ("its name is its ID", vec![("fable", "fable")]),
        (
            "two models are called so",
            vec![
                ("claude-fable-5-1", "Fable 5.1"),
                ("claude-fable-5-2", "Fable 5.2"),
            ],
        ),
    ];
    let mut screen = with_usage(vec![window(Some(7 * DAY), Some("fable"))], cx);
    for (case, offered) in cases {
        offer(&mut screen, &offered, cx);
        assert!(screen.sees("Weekly limit for one model: 40%", cx), "{case}");
    }
}
