#![allow(clippy::unwrap_used)]

mod screen;

use gpui_kit::{
    Bounds, Pixels, Role, TestAppContext, px, size,
    test::{TestQueryExt, TestWindowExt},
};
use runtime_app::{network::set, window::Page};
use runtime_protocol::{
    account::{ChoiceState, ChoiceStatus, OfferedModel, RouteStatus},
    id::{AccountId, HarnessId, ModelId, RouteId},
    settings::{Account, AccountKind, Route, RouteChoice, SettingId},
};
use screen::{Runtime, Screen, choice, new_network, read, route, subscription};
use ui_appearance::TextSize;

const FLASH: &str = "DeepSeek V4.1 Flash 1214";
const FLASH_TEE: &str = "DeepSeek V4.1 Flash 1214 (TEE)";
const FLASH_BATCH: &str = "DeepSeek V4.1 Flash 1214 (batch)";
const BANANA: &str = "Google: Nano Banana 2 Lite (Gemini 3.1 Flash Lite Image) (batch)";
const SHORT: &str = "Opus";

/// Models by ID, with the names that OpenRouter gives them.
fn offered() -> Vec<OfferedModel> {
    let models = [
        ("short", SHORT),
        ("flash", "DeepSeek: DeepSeek V4.1 Flash 1214"),
        ("flash-tee", "DeepSeek: DeepSeek V4.1 Flash 1214 (TEE)"),
        ("flash-batch", "DeepSeek: DeepSeek V4.1 Flash 1214 (batch)"),
        ("banana", BANANA),
    ];
    let models = models.map(|(model, name)| OfferedModel {
        model: ModelId::new(model),
        name: name.to_owned(),
        context_tokens: Some(1_000_000),
        input_price: Some(20_000),
        output_price: Some(100_000),
        can_use_tools: Some(true),
        efforts: Vec::new(),
        is_unconfirmed: false,
    });
    models.to_vec()
}

/// The routes page in the smallest window with the largest text, with a route
/// that has a step for each of these models.
fn smallest_window(account_name: &str, models: &[&str], cx: &mut TestAppContext) -> Screen {
    let (account, saved) = subscription(account_name);
    let steps = models.iter().map(|model| vec![choice(account, model)]);
    let everyday = route("Everyday", steps.collect());
    let everyday = set(SettingId::Route(RouteId::generate()), &everyday);
    let settings = [new_network(), saved, vec![everyday]].concat();
    let offers = |runtime: &mut Runtime| runtime.models = offered();
    let mut screen = Screen::open_with(Page::Routes, settings, offers, cx);
    cx.simulate_window_resize(screen.window, size(px(760.), px(480.)));
    cx.update(|cx| {
        ui_appearance::change(cx, |chosen| chosen.text_size = TextSize::ExtraLarge);
    });
    assert!(screen.asked(cx).is_empty());
    screen
}

/// Every row holds its texts, starts below the one before it, and is in the window.
fn assert_apart(rows: &[(Bounds<Pixels>, Vec<Bounds<Pixels>>)]) {
    for (row, texts) in rows {
        assert!(row.right() <= px(760.), "{row:?}");
        for text in texts {
            assert!(text.size.width > px(60.), "{text:?}");
            assert!(row.top() <= text.top(), "{row:?} {text:?}");
            assert!(text.bottom() <= row.bottom(), "{row:?} {text:?}");
            assert!(text.right() <= row.right(), "{row:?} {text:?}");
        }
    }

    for pair in rows.windows(2) {
        assert!(pair[0].0.bottom() <= pair[1].0.top(), "{pair:?}");
    }
}

#[gpui_kit::test]
fn every_model_and_account_to_choose_from_has_room_for_its_name(cx: &mut TestAppContext) {
    let account = "Personal Claude for the evenings and weekends";
    let mut screen = smallest_window(account, &[], cx);
    screen.click("Add model", cx);
    assert!(screen.asked(cx).is_empty());

    let names = [SHORT, FLASH, FLASH_TEE, FLASH_BATCH, BANANA];
    let rows = screen.act(cx, |window, _| {
        names.map(|name| {
            let row = window.find_by_label(name);
            let id = row.path().last().unwrap().clone();
            let text = window.within(id).find("name").bounds();
            (row.bounds(), vec![text])
        })
    });
    assert_apart(&rows);
    let height = |at: usize| rows[at].1[0].size.height;
    assert!(height(4) >= height(0) * 2., "{rows:?}");

    let (entry, text) = screen.act(cx, |window, _| {
        let entry = window.find_by_label(account);
        let id = entry.path().last().unwrap().clone();
        let text = window.within(id).find("name").bounds();
        (entry.bounds(), text)
    });
    assert_apart(&[(entry, vec![text])]);
    assert!(text.size.height >= height(0) * 2., "{text:?}");
}

#[gpui_kit::test]
fn every_step_of_a_route_has_room_for_its_names(cx: &mut TestAppContext) {
    let models = ["short", "flash", "flash-tee", "flash-batch", "banana"];
    let screen = smallest_window("Personal Claude for the evenings", &models, cx);
    let names = [SHORT, FLASH, FLASH_TEE, FLASH_BATCH, BANANA];
    let rows = screen.act(cx, |window, _| {
        names.map(|name| {
            let label = format!("claude, {name}, Personal Claude for the evenings");
            let row = window.find_by_label(&label);
            let id = row.path().last().unwrap().clone();
            let texts = ["harness", "model", "account"];
            let texts = texts.map(|text| window.within(id.clone()).find(text).bounds());
            (row.bounds(), texts.to_vec())
        })
    });
    assert_apart(&rows);
    let height = |at: usize| rows[at].1[1].size.height;
    assert!(height(4) >= height(0) * 2., "{rows:?}");
}

#[gpui_kit::test]
fn a_search_finds_the_full_name_and_the_id(cx: &mut TestAppContext) {
    let mut screen = smallest_window("Personal", &[], cx);
    screen.click("Add model", cx);
    assert!(screen.asked(cx).is_empty());
    for (search, found) in [
        ("deepseek: deepseek 1214 (tee)", vec![FLASH_TEE]),
        ("flash-batch", vec![FLASH_BATCH]),
        ("google: banana", vec![BANANA]),
    ] {
        screen.press("ctrl-a", cx);
        screen.write(search, cx);
        let shown = screen.act(cx, |window, _| {
            let rows = window.find_all_by_role(Role::ListBoxOption);
            let names = rows.iter().map(|row| row.label().unwrap().to_owned());
            names.collect::<Vec<_>>()
        });
        assert_eq!(shown, found, "{search}");
    }
}

fn free_account() -> Account {
    Account {
        name: "OpenCode".to_owned(),
        kind: AccountKind::Free {
            harness: HarnessId::new("opencode"),
        },
        monthly_limit: None,
    }
}

fn free_choice(model: &str) -> RouteChoice {
    RouteChoice {
        harness: HarnessId::new("opencode"),
        ..choice(AccountId::OPENCODE_FREE, model)
    }
}

fn free_models() -> Vec<OfferedModel> {
    let models = [("big-pickle", "Big Pickle"), ("iceman", "Iceman")];
    let models = models.map(|(model, name)| OfferedModel {
        model: ModelId::new(model),
        name: name.to_owned(),
        context_tokens: None,
        input_price: None,
        output_price: None,
        can_use_tools: None,
        efforts: Vec::new(),
        is_unconfirmed: false,
    });
    models.to_vec()
}

#[gpui_kit::test]
fn a_free_model_brings_its_account_and_the_next_one_uses_it(cx: &mut TestAppContext) {
    let id = SettingId::Route(RouteId::generate());
    let everyday = set(id.clone(), &route("Everyday", Vec::new()));
    let settings = [new_network(), vec![everyday]].concat();
    let mut screen = Screen::open(Page::Routes, settings, cx);
    screen.runtime.models = free_models();
    screen.click("Add model", cx);
    assert!(screen.asked(cx).is_empty());
    screen.click("See which", cx);
    let about = "https://opencode.ai/v2/docs/console/models/";
    assert_eq!(cx.opened_url().as_deref(), Some(about));

    screen.click("Big Pickle", cx);
    screen.click("Next", cx);
    screen.click("Add to route", cx);
    let changes = screen.saved(cx);
    let account = SettingId::Account(AccountId::OPENCODE_FREE);
    assert_eq!(changes.len(), 2);
    assert_eq!(read::<Account>(&changes, &account), free_account());
    let pickle = vec![free_choice("big-pickle")];
    let saved: Route = read(&changes, &id);
    assert_eq!(saved, route("Everyday", vec![pickle.clone()]));
    assert!(screen.sees("opencode, Big Pickle, OpenCode", cx));

    screen.click("Add model", cx);
    assert!(screen.asked(cx).is_empty());
    screen.click("Iceman", cx);
    screen.click("Next", cx);
    screen.click("Add to route", cx);
    let changes = screen.saved(cx);
    assert_eq!(changes.len(), 1);
    let saved: Route = read(&changes, &id);
    let steps = vec![pickle, vec![free_choice("iceman")]];
    assert_eq!(saved, route("Everyday", steps));
}

#[gpui_kit::test]
fn the_account_of_free_models_is_not_among_the_accounts(cx: &mut TestAppContext) {
    let id = SettingId::Account(AccountId::OPENCODE_FREE);
    let (_, saved) = subscription("Personal");
    let free = vec![set(id, &free_account())];
    let settings = [new_network(), saved, free].concat();
    let screen = Screen::open(Page::Accounts, settings, cx);
    let cards = screen.act(cx, |window, _| {
        let cards = window.find_all_by_role(Role::Group);
        let names = cards.iter().map(|card| card.label().unwrap().to_owned());
        names.collect::<Vec<_>>()
    });
    assert_eq!(cards, ["Personal, claude"]);
}

#[gpui_kit::test]
fn the_models_of_an_own_account_are_shown_before_free_ones(cx: &mut TestAppContext) {
    let (account, saved) = subscription("Personal");
    let free = SettingId::Account(AccountId::OPENCODE_FREE);
    let id = SettingId::Route(RouteId::generate());
    let others = vec![
        set(free, &free_account()),
        set(id.clone(), &route("Everyday", Vec::new())),
    ];
    let settings = [new_network(), saved, others].concat();
    let mut screen = Screen::open(Page::Routes, settings, cx);
    screen.runtime.models = offered();
    screen.click("Add model", cx);
    assert!(screen.asked(cx).is_empty());
    screen.click(SHORT, cx);
    screen.click("Next", cx);
    screen.click("Add to route", cx);
    let saved: Route = read(&screen.saved(cx), &id);
    let steps = vec![vec![choice(account, "short")]];
    assert_eq!(saved, route("Everyday", steps));
}

#[gpui_kit::test]
fn an_unconfirmed_model_says_so_where_it_is_chosen_and_used(cx: &mut TestAppContext) {
    let (account, saved) = subscription("Personal");
    let id = RouteId::generate();
    let everyday = route("Everyday", vec![vec![choice(account, "flash")]]);
    let everyday = set(SettingId::Route(id), &everyday);
    let settings = [new_network(), saved, vec![everyday]].concat();
    let offers = |runtime: &mut Runtime| {
        runtime.models = offered();
        runtime.models[1].is_unconfirmed = true;
        runtime.routes = vec![RouteStatus {
            route: id,
            choices: vec![ChoiceStatus {
                choice: choice(account, "flash"),
                state: ChoiceState::NotConfirmed,
                sandboxed: None,
            }],
        }];
    };
    let mut screen = Screen::open_with(Page::Routes, settings, offers, cx);
    assert!(screen.sees("Not confirmed for this account", cx));

    screen.click("Add model", cx);
    assert!(screen.asked(cx).is_empty());
    assert!(screen.sees(SHORT, cx));
    screen.click(&format!("{FLASH}, not confirmed for this account"), cx);
    screen.click("Next", cx);
    screen.click("Add to route", cx);
    let saved: Route = read(&screen.saved(cx), &SettingId::Route(id));
    assert_eq!(saved.steps[1].choices, [choice(account, "flash")]);
}

#[gpui_kit::test]
fn the_id_of_a_model_that_the_list_leaves_out_can_be_entered(cx: &mut TestAppContext) {
    let (account, saved) = subscription("Personal");
    let id = SettingId::Route(RouteId::generate());
    let everyday = set(id.clone(), &route("Everyday", Vec::new()));
    let settings = [new_network(), saved, vec![everyday]].concat();
    let mut screen = Screen::open(Page::Routes, settings, cx);
    screen.runtime.models = offered();
    screen.runtime.may_have_more_models = true;
    screen.click("Add model", cx);
    assert!(screen.asked(cx).is_empty());

    assert!(screen.sees("Get the list again", cx));
    screen.click("Enter a model ID", cx);
    assert!(!screen.sees(SHORT, cx) && !screen.sees("Get the list again", cx));
    screen.click("Choose from the list", cx);
    assert!(screen.sees(SHORT, cx) && screen.sees("Get the list again", cx));
    screen.click("Enter a model ID", cx);
    screen.write("made-up-large", cx);
    screen.click("Next", cx);
    screen.click("Add to route", cx);
    let saved: Route = read(&screen.saved(cx), &id);
    let steps = vec![vec![choice(account, "made-up-large")]];
    assert_eq!(saved, route("Everyday", steps));
}
