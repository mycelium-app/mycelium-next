#![allow(clippy::unwrap_used)]

mod screen;

use std::collections::BTreeMap;

use gpui_kit::{
    Role, TestAppContext, VisualTestContext, component::WindowExt, px, size, test::TestQueryExt,
};
use runtime_app::{
    harnesses::typed_value,
    network::{Changes, handover_id, set},
    window::Page,
};
use runtime_client::Update;
use runtime_protocol::{
    command::{Command, HarnessState, HarnessSummary, MachineSummary, Reply},
    harness::{
        Compaction, HarnessSettingList, HarnessSettings, MainSettings, OwnSetting, SettingKind,
    },
    id::{HarnessId, MachineId},
    raw::RawJson,
    settings::{Handover, Percent, SettingId},
};
use screen::{Screen, atlas_summary, new_network, read, refused};

fn claude() -> HarnessId {
    HarnessId::new("claude")
}

fn codex() -> HarnessId {
    HarnessId::new("codex")
}

fn harness(id: HarnessId, name: &str) -> HarnessSummary {
    HarnessSummary {
        harness: id,
        account: None,
        sandboxed: false,
        name: name.to_owned(),
        state: HarnessState::Ready,
        takes_images: true,
        models: Vec::new(),
    }
}

fn own(name: &str, kind: SettingKind) -> OwnSetting {
    OwnSetting {
        name: name.to_owned(),
        description: format!("What {name} does"),
        section: "General".to_owned(),
        kind,
        set_by_runtime: false,
    }
}

fn offered(harness: HarnessId, main: &[&str], own: Vec<OwnSetting>) -> HarnessSettingList {
    HarnessSettingList {
        harness,
        version: Some("2.0.0".to_owned()),
        main: main.iter().map(|name| (*name).to_owned()).collect(),
        defaults: MainSettings {
            compaction: Some(Compaction::Harness),
            compact_at: Some(Percent::whole(80)),
            web_search: Some(true),
            send_usage_data: Some(false),
            ..MainSettings::default()
        },
        own,
    }
}

/// Claude Code and Codex are installed, and offer a few settings.
fn two_harnesses(settings: Changes, cx: &mut TestAppContext) -> Screen {
    let settings = [new_network(), settings].concat();
    let mut screen = Screen::open(Page::Harnesses, settings, cx);
    screen.runtime.harnesses = vec![harness(claude(), "Claude Code"), harness(codex(), "Codex")];
    let main = [
        "compaction",
        "compact_at",
        "extra_instructions",
        "highest_effort",
        "web_search",
        "reply_language",
        "send_usage_data",
    ];
    let choices = vec!["dark".to_owned(), "light".to_owned()];
    let decided = OwnSetting {
        set_by_runtime: true,
        ..own("model", SettingKind::Text)
    };
    screen.runtime.harness_settings = vec![
        offered(
            claude(),
            &main,
            vec![
                own("theme", SettingKind::Choice(choices)),
                own("retries", SettingKind::Number),
                decided,
            ],
        ),
        offered(
            codex(),
            &["compaction", "web_search", "send_usage_data"],
            Vec::new(),
        ),
    ];
    screen.tell(Update::Connected);
    assert!(screen.asked(cx).is_empty());
    screen
}

fn main_settings(harness: Option<HarnessId>, main: MainSettings) -> Changes {
    let settings = HarnessSettings {
        main,
        ..HarnessSettings::default()
    };
    vec![set(SettingId::Harness(harness), &settings)]
}

fn saved(
    screen: &mut Screen,
    harness: Option<HarnessId>,
    cx: &mut TestAppContext,
) -> HarnessSettings {
    let changes = screen.saved(cx);
    read(&changes, &SettingId::Harness(harness))
}

#[gpui_kit::test]
fn a_shared_setting_starts_from_what_runtime_uses(cx: &mut TestAppContext) {
    let mut screen = two_harnesses(Vec::new(), cx);
    assert!(screen.sees("Compaction: The harness's own", cx));
    assert!(!screen.sees("Fast mode", cx));

    screen.choose("Compact when context reaches: 80%", "90%", cx);
    let settings = saved(&mut screen, None, cx);
    let expected = MainSettings {
        compact_at: Some(Percent::whole(90)),
        ..MainSettings::default()
    };
    assert_eq!(settings.main, expected);
    assert!(screen.sees("Compact when context reaches: 90%", cx));
}

#[gpui_kit::test]
fn a_harness_follows_the_shared_settings_until_it_has_its_own(cx: &mut TestAppContext) {
    let shared = MainSettings {
        compaction: Some(Compaction::Off),
        ..MainSettings::default()
    };
    let mut screen = two_harnesses(main_settings(None, shared), cx);
    screen.click("Codex", cx);
    assert!(screen.sees("Compaction: Off", cx));
    assert!(!screen.sees("Compact when context reaches: 80%", cx));
    assert!(!screen.sees("Use shared setting: Compaction", cx));

    screen.choose("Compaction: Off", "The harness's own", cx);
    let settings = saved(&mut screen, Some(codex()), cx);
    assert_eq!(settings.main.compaction, Some(Compaction::Harness));

    screen.choose("Compaction: The harness's own", "Runtime", cx);
    let settings = saved(&mut screen, Some(codex()), cx);
    assert_eq!(settings.main.compaction, Some(Compaction::Runtime));

    screen.click("Use shared setting: Compaction", cx);
    let settings = saved(&mut screen, Some(codex()), cx);
    assert_eq!(settings, HarnessSettings::default());
    assert!(screen.sees("Compaction: Off", cx));
}

#[gpui_kit::test]
fn a_harness_page_fits_the_smallest_window_and_wide_ones(cx: &mut TestAppContext) {
    let own = MainSettings {
        compact_at: Some(Percent::whole(70)),
        ..MainSettings::default()
    };
    let screen = two_harnesses(main_settings(Some(claude()), own), cx);
    screen.click("Claude Code", cx);
    for width in [px(760.), px(1280.)] {
        let window = VisualTestContext::from_window(screen.window, cx);
        window.simulate_resize(size(width, px(720.)));
        let labels = [
            "Compaction: The harness's own",
            "Compact when context reaches: 70%",
            "Use shared setting: Compact when context reaches",
        ];
        let [long, short, back] = screen.act(cx, |window, _| {
            labels.map(|label| window.find_by_label(label).bounds())
        });
        assert_eq!(long.size.width, short.size.width, "{width}");
        assert!(short.right() < back.left(), "{width}");
        assert!(back.right() <= width - px(20.), "{width}: {back:?}");
    }
}

#[gpui_kit::test]
fn the_highest_effort_can_be_set_and_unset(cx: &mut TestAppContext) {
    let mut screen = two_harnesses(Vec::new(), cx);
    let no_maximum = "Highest reasoning effort allowed: No maximum";
    screen.choose(no_maximum, "Medium", cx);
    let settings = saved(&mut screen, None, cx);
    let main = serde_json::to_value(&settings.main).unwrap();
    assert_eq!(main["highest_effort"], "medium");

    screen.choose("Highest reasoning effort allowed: Medium", "No maximum", cx);
    let settings = saved(&mut screen, None, cx);
    assert_eq!(settings.main, MainSettings::default());
    assert!(screen.sees(no_maximum, cx));
}

#[gpui_kit::test]
fn settings_that_only_a_newer_version_can_read_are_not_replaced(cx: &mut TestAppContext) {
    let newer = RawJson::parse(r#"{"main":{},"added_later":true}"#.to_owned()).unwrap();
    let settings = vec![(SettingId::Harness(None), Some(newer))];
    let mut screen = two_harnesses(settings, cx);
    screen.choose("Compact when context reaches: 80%", "90%", cx);
    assert!(screen.asked(cx).is_empty());
    let notices = screen.act(cx, |window, cx| window.notifications(cx).len());
    assert_eq!(notices, 1);
}

#[gpui_kit::test]
fn without_a_reply_language_the_agent_follows_the_person(cx: &mut TestAppContext) {
    let mut screen = two_harnesses(Vec::new(), cx);
    let follows = "Reply language: Same as yours";
    screen.choose(follows, "German", cx);
    let settings = saved(&mut screen, None, cx);
    assert_eq!(settings.main.reply_language.as_deref(), Some("German"));

    screen.choose("Reply language: German", "Same as yours", cx);
    let settings = saved(&mut screen, None, cx);
    assert_eq!(settings.main.reply_language, None);
    assert!(screen.sees(follows, cx));
}

#[gpui_kit::test]
fn claude_code_says_what_goes_with_its_usage_data(cx: &mut TestAppContext) {
    let mut screen = two_harnesses(Vec::new(), cx);
    let line = "Off also turns off some features, such as ultrareview, the advisor and skills from MCP servers";
    assert!(!screen.sees(line, cx));
    screen.click("Codex", cx);
    assert!(!screen.sees(line, cx));
    screen.click("Claude Code", cx);
    assert!(screen.sees(line, cx));

    screen.click("Send usage data to its maker", cx);
    let settings = saved(&mut screen, Some(claude()), cx);
    assert_eq!(settings.main.send_usage_data, Some(true));
    assert!(!screen.sees(line, cx));
}

#[gpui_kit::test]
fn instructions_are_written_in_a_dialog(cx: &mut TestAppContext) {
    let mut screen = two_harnesses(Vec::new(), cx);
    screen.click("Edit: Extra instructions", cx);
    screen.write("Use British English", cx);
    screen.click("Save", cx);

    let settings = saved(&mut screen, None, cx);
    let expected = Some("Use British English".to_owned());
    assert_eq!(settings.main.extra_instructions, expected);

    screen.click("Edit: Extra instructions", cx);
    screen.press("ctrl-a", cx);
    screen.press("backspace", cx);
    screen.click("Save", cx);
    let settings = saved(&mut screen, None, cx);
    assert_eq!(settings.main.extra_instructions, None);
}

#[gpui_kit::test]
fn a_refused_setting_is_taken_back(cx: &mut TestAppContext) {
    let mut screen = two_harnesses(Vec::new(), cx);
    screen.choose("Compaction: The harness's own", "Off", cx);
    let (_, answer) = screen.asked_one(cx);
    assert!(screen.sees("Compaction: Off", cx));

    answer.send(refused("Another change came first")).unwrap();
    assert!(screen.sees("Compaction: The harness's own", cx));
    assert!(screen.sees("Try again", cx));
}

#[gpui_kit::test]
fn a_harness_s_own_setting_is_chosen_typed_and_put_back(cx: &mut TestAppContext) {
    let mut screen = two_harnesses(Vec::new(), cx);
    screen.click("Claude Code", cx);
    screen.click("Every setting", cx);
    assert!(!screen.sees("model: Default", cx));

    screen.choose("theme: Default", "dark", cx);
    let settings = saved(&mut screen, Some(claude()), cx);
    assert_eq!(settings.own["theme"].as_str(), "\"dark\"");

    screen.choose("retries: Default", "Enter a value", cx);
    screen.write("many", cx);
    screen.press("enter", cx);
    assert!(screen.sees("Enter a number, such as 10", cx));
    screen.press("ctrl-a", cx);
    screen.write("3", cx);
    screen.press("enter", cx);
    let settings = saved(&mut screen, Some(claude()), cx);
    assert_eq!(settings.own["retries"].as_str(), "3");
    assert_eq!(settings.own["theme"].as_str(), "\"dark\"");

    screen.choose("theme: dark", "Default", cx);
    let settings = saved(&mut screen, Some(claude()), cx);
    assert!(!settings.own.contains_key("theme"));
}

#[gpui_kit::test]
fn every_setting_can_be_searched_and_narrowed_to_the_changed_ones(cx: &mut TestAppContext) {
    let mut screen = two_harnesses(Vec::new(), cx);
    screen.click("Claude Code", cx);
    screen.click("Every setting", cx);
    screen.click("Search settings", cx);
    screen.write("RETR", cx);
    assert!(screen.sees("retries: Default", cx));
    assert!(!screen.sees("theme: Default", cx));

    screen.press("ctrl-a", cx);
    screen.press("backspace", cx);
    screen.choose("theme: Default", "light", cx);
    screen.saved(cx);
    screen.click("Changed", cx);
    assert!(screen.sees("theme: light", cx));
    assert!(!screen.sees("retries: Default", cx));

    screen.click("Codex", cx);
    screen.click("Claude Code", cx);
    assert!(screen.sees("retries: Default", cx));
}

#[gpui_kit::test]
fn settings_that_could_not_be_read_can_be_read_again(cx: &mut TestAppContext) {
    let mut screen = two_harnesses(Vec::new(), cx);
    let lists = std::mem::take(&mut screen.runtime.harness_settings);
    screen.tell(Update::Connected);
    for (command, answer) in screen.asked(cx) {
        assert!(matches!(command, Command::ListHarnessSettings { .. }));
        answer.send(refused("Claude Code did not start")).unwrap();
    }

    assert!(screen.sees("Claude Code did not start", cx));
    screen.click("Try again", cx);
    screen.runtime.harness_settings = lists;
    assert!(screen.asked(cx).is_empty());
    assert!(screen.sees("Compaction: The harness's own", cx));
}

#[gpui_kit::test]
fn a_chat_is_handed_over_when_the_person_says(cx: &mut TestAppContext) {
    let mut screen = two_harnesses(Vec::new(), cx);
    screen.click("Handover", cx);
    screen.choose("Hand over when 5-hour usage reaches: 98%", "90%", cx);
    let changes = screen.saved(cx);
    let handover: Handover = read(&changes, &handover_id());
    let expected = Handover {
        five_hours: Percent::whole(90),
        ..Handover::default()
    };
    assert_eq!(handover, expected);

    screen.click("Hand over earlier if the next step may not fit", cx);
    let (command, answer) = screen.asked_one(cx);
    let Command::ChangeSettings { changes, .. } = command else {
        panic!("not a change: {command:?}");
    };
    let handover: Handover = read(&changes, &handover_id());
    assert!(!handover.if_next_step_may_not_fit);
    answer.send(Ok(Reply::Done)).unwrap();
}

#[gpui_kit::test]
fn an_answer_that_comes_late_does_not_bring_older_settings_back(cx: &mut TestAppContext) {
    let mut screen = two_harnesses(Vec::new(), cx);
    screen.click("Handover", cx);
    screen.choose("Hand over when 5-hour usage reaches: 98%", "90%", cx);
    let (_, answer) = screen.asked_one(cx);
    let newer = Handover {
        five_hours: Percent::whole(90),
        week: Percent::whole(80),
        ..Handover::default()
    };
    screen.change_elsewhere(handover_id(), &newer);
    screen.read_again(cx);
    screen.click("Hand over earlier if the next step may not fit", cx);
    answer.send(Ok(Reply::Done)).unwrap();

    let saved: Handover = read(&screen.saved(cx), &handover_id());
    let expected = Handover {
        if_next_step_may_not_fit: false,
        ..newer
    };
    assert_eq!(saved, expected);
}

/// Every setting of Claude Code, of which the person has set `retries` if `has_own`, in a
/// network of machines that have these versions of it.
fn on_machines(
    has_own: bool,
    versions: &[(&str, Option<&str>)],
    cx: &mut TestAppContext,
) -> Screen {
    let mut settings = HarnessSettings::default();
    if has_own {
        let retries = RawJson::of(&3).unwrap();
        settings.own.insert("retries".to_owned(), retries);
    }

    let chosen = vec![set(SettingId::Harness(Some(claude())), &settings)];
    let mut screen = two_harnesses(chosen, cx);
    screen.runtime.machines = versions
        .iter()
        .map(|(name, version)| {
            let version = version.map(|version| (claude(), version.to_owned()));
            MachineSummary {
                machine: MachineId::new(format!("{name}-id")),
                name: (*name).to_owned(),
                harness_versions: version.into_iter().collect::<BTreeMap<_, _>>(),
                ..atlas_summary()
            }
        })
        .collect();
    screen.read_again(cx);
    screen.click("Claude Code", cx);
    screen.click("Every setting", cx);
    screen
}

fn warns(screen: &Screen, cx: &mut TestAppContext) -> bool {
    screen.act(cx, |window, _| {
        let notes = window.find_all_by_role(Role::Note).into_iter();
        let mut labels = notes.filter_map(|note| note.label().map(str::to_owned));
        labels.any(|label| label.contains("This list was made for"))
    })
}

const MADE_FOR: &str = "This list was made for 2.0.0, so a setting you chose may not work there.";

#[gpui_kit::test]
fn a_machine_with_a_different_version_is_named_with_it(cx: &mut TestAppContext) {
    let versions = [("atlas", Some("2.0.1")), ("orion", Some("2.0.0"))];
    let screen = on_machines(true, &versions, cx);

    let line = format!("atlas has Claude Code 2.0.1. {MADE_FOR}");
    assert!(screen.sees(&line, cx));
}

#[gpui_kit::test]
fn two_machines_with_different_versions_are_named(cx: &mut TestAppContext) {
    let versions = [("atlas", Some("2.0.1")), ("orion", Some("1.9.0"))];
    let screen = on_machines(true, &versions, cx);

    let line = format!("atlas and orion have other versions of Claude Code. {MADE_FOR}");
    assert!(screen.sees(&line, cx));
}

#[gpui_kit::test]
fn of_many_machines_with_different_versions_two_are_named(cx: &mut TestAppContext) {
    let names = ["atlas", "cedar", "elm", "orion", "willow"];
    let screen = on_machines(true, &names.map(|name| (name, Some("2.0.1"))), cx);

    let line = format!("atlas, cedar and 3 others have other versions of Claude Code. {MADE_FOR}");
    assert!(screen.sees(&line, cx));
}

#[gpui_kit::test]
fn nothing_is_said_of_versions_without_a_setting_of_the_person(cx: &mut TestAppContext) {
    let screen = on_machines(false, &[("atlas", Some("2.0.1"))], cx);

    assert!(!warns(&screen, cx));
}

#[gpui_kit::test]
fn nothing_is_said_of_the_version_that_the_list_was_made_for(cx: &mut TestAppContext) {
    let screen = on_machines(true, &[("atlas", Some("2.0.0"))], cx);

    assert!(!warns(&screen, cx));
}

#[gpui_kit::test]
fn nothing_is_said_of_a_version_that_is_not_known(cx: &mut TestAppContext) {
    let screen = on_machines(true, &[("atlas", None)], cx);

    assert!(!warns(&screen, cx));
}

#[gpui_kit::test]
fn nothing_is_said_of_versions_with_a_list_of_an_older_machine(cx: &mut TestAppContext) {
    let mut screen = on_machines(true, &[("atlas", Some("2.0.1"))], cx);
    assert!(warns(&screen, cx));

    screen.runtime.harness_settings[0].version = None;
    screen.tell(Update::Connected);
    assert!(screen.asked(cx).is_empty());

    assert!(screen.sees("retries: 3", cx));
    assert!(!warns(&screen, cx));
}

#[test]
fn a_typed_value_has_to_be_of_the_setting_s_kind() {
    let json = SettingKind::Json;
    assert_eq!(
        typed_value(&json, "[1, 2]").unwrap(),
        serde_json::json!([1, 2])
    );
    assert!(typed_value(&json, "null").is_err());
    assert!(typed_value(&json, "{").is_err());
    assert_eq!(typed_value(&SettingKind::Number, " 1.5 ").unwrap(), 1.5);
    assert!(typed_value(&SettingKind::Number, "\"1\"").is_err());
    assert_eq!(typed_value(&SettingKind::Text, "10").unwrap(), "10");
    assert!(typed_value(&SettingKind::Text, " ").is_err());
}

fn choices(screen: &Screen, control: &str, cx: &mut TestAppContext) -> Vec<String> {
    screen.click(control, cx);
    let choices = screen.act(cx, |window, _| {
        let items = window.find_all_by_role(Role::MenuItem).into_iter();
        items.map(|item| item.label().unwrap().to_owned()).collect()
    });
    screen.press("escape", cx);
    choices
}

#[gpui_kit::test]
fn the_efforts_are_offered_in_order_for_all_harnesses_and_for_one(cx: &mut TestAppContext) {
    let mut screen = Screen::open(Page::Harnesses, new_network(), cx);
    screen.runtime.harnesses = vec![harness(codex(), "Codex")];
    let main = ["effort", "highest_effort"];
    screen.runtime.harness_settings = vec![offered(codex(), &main, Vec::new())];
    screen.tell(Update::Connected);
    assert!(screen.asked(cx).is_empty());
    let efforts = ["Low", "Medium", "High", "Extra high", "Max"];
    let effort = "Reasoning effort: Its own setting";
    let highest = "Highest reasoning effort allowed: No maximum";

    assert_eq!(choices(&screen, effort, cx), efforts);
    let with_no_maximum = [&["No maximum"][..], &efforts].concat();
    assert_eq!(choices(&screen, highest, cx), with_no_maximum);

    screen.click("Codex", cx);
    assert_eq!(choices(&screen, effort, cx), efforts);
    assert_eq!(choices(&screen, highest, cx), efforts);
}
