#![allow(clippy::unwrap_used)]

mod screen;

use std::collections::BTreeMap;

use gpui_kit::{
    Role, TestAppContext,
    test::{TestQueryExt, TestWindowExt},
};
use runtime_app::{
    network::{Changes, set},
    window::{Page, Start},
};
use runtime_protocol::{
    command::Command,
    id::GroupId,
    notifications::{Level, Notifications, Request},
    settings::{Group, SettingId},
};
use screen::{Screen, new_network, no_group, read, refused};

fn named(name: &str) -> Group {
    Group {
        name: name.to_owned(),
        ..no_group()
    }
}

/// Two groups and No Group, all of which tell of everything.
fn with_groups() -> (Changes, GroupId, GroupId) {
    let (personal, work) = (GroupId::generate(), GroupId::generate());
    let setting = Notifications {
        groups: BTreeMap::from([(personal, Level::Everything), (work, Level::Everything)]),
        no_group: Level::Everything,
        sound: false,
    };
    let mut settings = new_network();
    settings.extend([
        set(SettingId::Group(Some(personal)), &named("Personal")),
        set(SettingId::Group(Some(work)), &named("Work")),
        set(Notifications::setting_id(), &setting),
    ]);

    (settings, personal, work)
}

fn saved(screen: &mut Screen, cx: &mut TestAppContext) -> Notifications {
    let changes = screen.saved(cx);

    read(&changes, &Notifications::setting_id())
}

/// How many controls with this label are pressed.
fn pressed(screen: &Screen, label: &str, cx: &mut TestAppContext) -> usize {
    screen.act(cx, |window, _| {
        let found = window.find_all_by_label(label);
        let pressed = found
            .into_iter()
            .filter(|element| element.checked() == Some(true));

        pressed.count()
    })
}

/// Clicks the control with this label in the row `row`, from the top.
fn click_row(screen: &Screen, label: &str, row: usize, cx: &mut TestAppContext) {
    screen.act(cx, |window, cx| {
        let mut found = window.find_all_by_label(label);
        let place = found.remove(row).bounds().center();
        window.drag(place, place, cx);
    });
}

fn switch_is_on(screen: &Screen, cx: &mut TestAppContext) -> Option<bool> {
    screen.act(cx, |window, _| {
        let switches = window.find_all_by_role(Role::Switch);

        switches.first().and_then(|element| element.checked())
    })
}

fn flip_the_switch(screen: &Screen, cx: &mut TestAppContext) {
    screen.act(cx, |window, cx| {
        let switches = window.find_all_by_role(Role::Switch);
        let place = switches[0].bounds().center();
        window.drag(place, place, cx);
    });
}

/// The control that has the keyboard, and what it is. Neither is there if the
/// tests cannot see the focus of that control.
fn focused(screen: &Screen, cx: &mut TestAppContext) -> (Option<String>, Option<Role>) {
    screen.act(cx, |window, _| {
        let named = window.elements().into_iter();
        let mut named = named.filter(|element| element.label().is_some());
        let focused = named.find(|element| matches!(element.try_focused(), Ok(Some(true))));
        let label = focused
            .as_ref()
            .and_then(|element| element.label().map(ToOwned::to_owned));
        let role = focused.as_ref().and_then(|element| element.role());

        (label, role)
    })
}

#[gpui_kit::test]
fn the_page_shows_the_level_kept_for_each_group(cx: &mut TestAppContext) {
    let (settings, personal, work) = with_groups();
    let mut settings = settings;
    let setting = Notifications {
        groups: BTreeMap::from([(personal, Level::Everything), (work, Level::OnlyWhenNeeded)]),
        no_group: Level::Nothing,
        sound: false,
    };
    settings.push(set(Notifications::setting_id(), &setting));
    let screen = Screen::open(Page::Notifications, settings, cx);

    assert!(screen.sees("Personal", cx));
    assert!(screen.sees("Work", cx));
    assert!(screen.sees("No Group", cx));
    assert_eq!(pressed(&screen, "Everything", cx), 1);
    assert_eq!(pressed(&screen, "Only when it needs me", cx), 1);
    assert_eq!(pressed(&screen, "Nothing", cx), 1);
}

#[gpui_kit::test]
fn pressing_a_choice_saves_that_level_of_that_group(cx: &mut TestAppContext) {
    let (settings, personal, work) = with_groups();
    let mut screen = Screen::open(Page::Notifications, settings, cx);

    click_row(&screen, "Nothing", 1, cx);
    let kept = saved(&mut screen, cx);

    assert_eq!(kept.level(Some(work)), Level::Nothing);
    assert_eq!(kept.level(Some(personal)), Level::Everything);
    assert_eq!(kept.no_group, Level::Everything);
    assert_eq!(pressed(&screen, "Nothing", cx), 1);
}

#[gpui_kit::test]
fn two_choices_one_after_the_other_both_stay(cx: &mut TestAppContext) {
    let (settings, personal, work) = with_groups();
    let mut screen = Screen::open(Page::Notifications, settings, cx);

    click_row(&screen, "Nothing", 0, cx);
    click_row(&screen, "Only when it needs me", 1, cx);

    assert_eq!(pressed(&screen, "Nothing", cx), 1);
    assert_eq!(pressed(&screen, "Only when it needs me", cx), 1);
    saved(&mut screen, cx);
    let kept = saved(&mut screen, cx);

    assert_eq!(kept.level(Some(personal)), Level::Nothing);
    assert_eq!(kept.level(Some(work)), Level::OnlyWhenNeeded);
}

#[gpui_kit::test]
fn a_refused_choice_is_taken_back(cx: &mut TestAppContext) {
    let (settings, ..) = with_groups();
    let mut screen = Screen::open(Page::Notifications, settings, cx);
    let before = pressed(&screen, "Everything", cx);

    click_row(&screen, "Nothing", 1, cx);
    assert_eq!(pressed(&screen, "Nothing", cx), 1);
    let (_, answer) = screen.asked_one(cx);
    answer.send(refused("Runtime could not keep it")).unwrap();
    cx.run_until_parked();

    assert_eq!(pressed(&screen, "Everything", cx), before);
    assert_eq!(pressed(&screen, "Nothing", cx), 0);
    assert!(screen.sees("Try again", cx));
}

#[gpui_kit::test]
fn the_sound_switch_saves_at_once(cx: &mut TestAppContext) {
    let (settings, ..) = with_groups();
    let mut screen = Screen::open(Page::Notifications, settings, cx);
    assert_eq!(switch_is_on(&screen, cx), Some(false));

    flip_the_switch(&screen, cx);

    assert_eq!(switch_is_on(&screen, cx), Some(true));
    assert!(saved(&mut screen, cx).sound);
}

#[gpui_kit::test]
fn a_test_notification_that_cannot_be_shown_says_why(cx: &mut TestAppContext) {
    let mut screen = Screen::open(Page::Notifications, new_network(), cx);

    screen.click("Send a test", cx);
    let (command, answer) = screen.asked_one(cx);
    assert!(matches!(command, Command::Notifications(Request::SendTest)));
    let message = "This machine has no desktop that shows notifications";
    answer.send(refused(message)).unwrap();
    cx.run_until_parked();

    assert!(screen.sees("The test was not shown", cx));
    assert!(screen.is_described(message, cx));
    assert!(screen.sees("Try again", cx));
}

#[gpui_kit::test]
fn a_new_group_starts_with_everything(cx: &mut TestAppContext) {
    let mut screen = Screen::open(Page::Notifications, new_network(), cx);
    assert_eq!(pressed(&screen, "Everything", cx), 1);

    let personal = GroupId::generate();
    let (id, value) = set(SettingId::Group(Some(personal)), &named("Personal"));
    screen.runtime.settings.insert(id, value.unwrap());
    screen.read_again(cx);

    assert_eq!(pressed(&screen, "Everything", cx), 2);
    assert_eq!(pressed(&screen, "Nothing", cx), 0);
}

#[gpui_kit::test]
fn the_keyboard_reaches_the_page_in_order(cx: &mut TestAppContext) {
    let (settings, ..) = with_groups();
    let screen = Screen::open(Page::Notifications, settings, cx);
    let mut order: Vec<String> = Vec::new();
    let mut on_the_page = false;
    for _ in 0..40 {
        screen.press("tab", cx);
        let (label, role) = focused(&screen, cx);
        if let Some(label) = label {
            on_the_page |= label == "Send a test";
            if on_the_page {
                order.push(label);
            }
        }

        if role == Some(Role::Switch) {
            break;
        }
    }

    let names: Vec<&str> = order.iter().map(String::as_str).collect();
    assert_eq!(
        names,
        [
            "Send a test",
            "Everything",
            "Only when it needs me",
            "Nothing",
            "Everything",
            "Only when it needs me",
            "Nothing",
            "Everything",
            "Only when it needs me",
            "Nothing",
            "Play a sound",
        ]
    );
}

#[test]
fn the_page_can_be_opened_by_its_name() {
    let start = Start::from_arguments(&["notifications".to_owned()]).unwrap();

    assert_eq!(start, Start::Page(Page::Notifications));
}
