#![allow(clippy::unwrap_used)]

mod bus;

use std::{collections::BTreeMap, time::Duration};

use runtime_notify::{Bus, Button, Chosen, NotShown, Notice, Notifier};
use tokio::{sync::mpsc::UnboundedReceiver, time::timeout};

use crate::bus::{PrivateBus, Server, forge_signals, systemd};

fn notifier(bus: &PrivateBus) -> (Notifier, UnboundedReceiver<Chosen>) {
    Notifier::new(Bus::At(bus.address()))
}

fn notice(key: &str) -> Notice {
    Notice {
        key: key.to_owned(),
        app: "Atlas".to_owned(),
        desktop_entry: "com.example.atlas".to_owned(),
        title: "Orion".to_owned(),
        text: "willow is ready".to_owned(),
        buttons: vec![Button {
            id: "allow".to_owned(),
            label: "Allow".to_owned(),
        }],
        has_sound: false,
    }
}

async fn choice(choices: &mut UnboundedReceiver<Chosen>) -> Chosen {
    let chosen = timeout(Duration::from_secs(20), choices.recv()).await;

    chosen.unwrap().unwrap()
}

#[tokio::test]
async fn a_notification_arrives_with_app_desktop_entry_title_and_text() {
    let bus = PrivateBus::started();
    let mut server = Server::start(&bus, &["body", "actions"]).await;
    let (notifier, _choices) = notifier(&bus);

    notifier.show(notice("a")).await.unwrap();
    let shown = server.notification().await;

    assert_eq!(shown.app, "Atlas");
    assert_eq!(
        shown.hint::<String>("desktop-entry").unwrap(),
        "com.example.atlas"
    );
    assert_eq!(shown.hint::<u8>("urgency"), Some(1));
    assert_eq!(shown.title, "Orion");
    assert_eq!(shown.text, "willow is ready");
    assert_eq!(shown.actions, ["default", "Open", "allow", "Allow"]);
    assert_eq!(shown.icon, "");
    assert_eq!(shown.expire_timeout, -1);
}

#[tokio::test]
async fn markup_is_escaped_only_for_a_server_that_reads_it() {
    for (capabilities, expected) in [
        (&["body-markup"][..], "&lt;b&gt; &amp; co"),
        (&[][..], "<b> & co"),
    ] {
        let bus = PrivateBus::started();
        let mut server = Server::start(&bus, capabilities).await;
        let (notifier, _choices) = notifier(&bus);
        let mut marked = notice("a");
        marked.title = "<b> & co".to_owned();
        marked.text = "<b> & co".to_owned();

        notifier.show(marked).await.unwrap();
        let shown = server.notification().await;

        assert_eq!(shown.title, "<b> & co");
        assert_eq!(shown.text, expected);
    }
}

#[tokio::test]
async fn hidden_characters_go_and_long_text_is_cut_without_cutting_an_escape() {
    let bus = PrivateBus::started();
    let mut server = Server::start(&bus, &["body", "body-markup", "actions"]).await;
    let (notifier, _choices) = notifier(&bus);
    let mut untidy = notice("a");
    untidy.title = " \u{202e}Ori\u{7}on\u{2066}\u{200f}\u{61c}\r\n\t ready ".to_owned();
    untidy.text = "é".repeat(238) + "&" + "tail";

    notifier.show(untidy.clone()).await.unwrap();
    let shown = server.notification().await;

    assert_eq!(shown.title, "Orion ready");
    assert_eq!(shown.text, "é".repeat(238) + "&amp;…");
    assert_eq!(shown.actions, ["default", "Open"]);

    untidy.title = "é".repeat(81);
    untidy.text = "é".repeat(240);
    notifier.show(untidy).await.unwrap();
    let shown = server.notification().await;

    assert_eq!(shown.title, "é".repeat(79) + "…");
    assert_eq!(shown.text, "é".repeat(240));
}

#[tokio::test]
async fn the_same_key_closes_the_notification_before_it_and_shows_a_new_one() {
    let bus = PrivateBus::started();
    let mut server = Server::start(&bus, &["body", "actions"]).await;
    let (notifier, mut choices) = notifier(&bus);

    notifier.show(notice("a")).await.unwrap();
    let first = server.notification().await;
    notifier.show(notice("a")).await.unwrap();
    let second = server.notification().await;

    assert_eq!(server.closed().await, first.id);
    assert_eq!(second.replaces, 0);
    assert_ne!(second.id, first.id);

    server.action(first.id, "allow").await;
    server.action(second.id, "default").await;

    assert_eq!(choice(&mut choices).await.button, None);
    assert!(choices.try_recv().is_err());
}

#[tokio::test]
async fn a_notification_the_person_closed_is_not_closed_again() {
    let bus = PrivateBus::started();
    let mut server = Server::start(&bus, &["body", "actions"]).await;
    let (notifier, mut choices) = notifier(&bus);
    notifier.show(notice("a")).await.unwrap();
    let first = server.notification().await;
    notifier.show(notice("b")).await.unwrap();
    let other = server.notification().await;

    server.close_by_person(first.id).await;
    server.action(other.id, "default").await;
    choice(&mut choices).await;
    assert_eq!(server.closed().await, other.id);
    notifier.show(notice("a")).await.unwrap();
    server.notification().await;

    assert!(server.nothing_closed());
}

#[tokio::test]
async fn invisible_characters_go_and_joiners_stay_without_buttons() {
    let bus = PrivateBus::started();
    let mut server = Server::start(&bus, &["body", "actions"]).await;
    let (notifier, _choices) = notifier(&bus);
    let mut hidden = notice("a");
    hidden.text =
        "wi\u{ad}l\u{180e}l\u{200b}o\u{2060}\u{2064}w\u{feff}\u{e0000}\u{e007f}".to_owned();

    notifier.show(hidden).await.unwrap();
    let shown = server.notification().await;

    assert_eq!(shown.text, "willow");
    assert_eq!(shown.actions, ["default", "Open"]);

    for (title, text) in [("Ori\u{200c}on", "willow"), ("Orion", "wil\u{200d}low")] {
        let mut joined = notice("a");
        joined.title = title.to_owned();
        joined.text = text.to_owned();

        notifier.show(joined).await.unwrap();
        let shown = server.notification().await;

        assert_eq!(shown.title, title);
        assert_eq!(shown.text, text);
        assert_eq!(shown.actions, ["default", "Open"]);
    }
}

#[tokio::test]
async fn a_click_is_reported_with_its_activation_token_and_button() {
    let bus = PrivateBus::started();
    let mut server = Server::start(&bus, &["body", "actions"]).await;
    let (notifier, mut choices) = notifier(&bus);

    notifier.show(notice("a")).await.unwrap();
    let first = server.notification().await;
    server.activation_token(first.id, "token-1").await;
    server.action(first.id, "default").await;

    assert_eq!(
        choice(&mut choices).await,
        Chosen {
            key: "a".to_owned(),
            button: None,
            activation_token: Some("token-1".to_owned()),
        }
    );
    assert_eq!(server.closed().await, first.id);

    notifier.show(notice("b")).await.unwrap();
    let second = server.notification().await;
    server.action(second.id, "allow").await;

    assert_eq!(
        choice(&mut choices).await,
        Chosen {
            key: "b".to_owned(),
            button: Some("allow".to_owned()),
            activation_token: None,
        }
    );
}

#[tokio::test]
async fn a_click_that_comes_before_the_answer_is_not_lost() {
    let bus = PrivateBus::started();
    let server = Server::start(&bus, &["body", "actions"]).await;
    server.click_before_answering();
    let (notifier, mut choices) = notifier(&bus);

    notifier.show(notice("a")).await.unwrap();

    assert_eq!(choice(&mut choices).await.key, "a");
}

#[tokio::test]
async fn a_second_click_chooses_nothing() {
    let bus = PrivateBus::started();
    let mut server = Server::start(&bus, &["body", "actions"]).await;
    let (notifier, mut choices) = notifier(&bus);
    notifier.show(notice("a")).await.unwrap();
    notifier.show(notice("b")).await.unwrap();
    let (first, second) = (server.notification().await, server.notification().await);

    server.action(first.id, "allow").await;
    server.action(first.id, "allow").await;
    server.action(second.id, "allow").await;

    assert_eq!(choice(&mut choices).await.key, "a");
    assert_eq!(choice(&mut choices).await.key, "b");
}

#[tokio::test]
async fn a_notification_that_the_server_confirms_late_can_be_clicked_and_withdrawn() {
    let bus = PrivateBus::started();
    let mut server = Server::start(&bus, &["body", "actions"]).await;
    server.answer_late();
    let (notifier, mut choices) = notifier(&bus);

    let first = show_too_slowly(&notifier, &mut server, "a").await;
    server.answer_now();
    server.action(first, "allow").await;
    assert_eq!(choice(&mut choices).await.key, "a");

    let second = show_too_slowly(&notifier, &mut server, "b").await;
    server.answer_now();
    notifier.withdraw("b").await;
    assert_eq!(server.closed().await, first);
    assert_eq!(server.closed().await, second);
}

/// Returns once the notifier no longer waits for the server.
async fn show_too_slowly(notifier: &Notifier, server: &mut Server, key: &str) -> u32 {
    let notifier = notifier.clone();
    let notice = notice(key);
    let showing = tokio::spawn(async move { notifier.show(notice).await });
    let shown = server.notification().await;
    tokio::time::pause();
    let answer = showing.await.unwrap();
    tokio::time::resume();

    assert_eq!(answer, Err(NotShown::TooSlow));
    shown.id
}

#[tokio::test]
async fn an_unknown_notification_or_action_chooses_nothing() {
    let bus = PrivateBus::started();
    let mut server = Server::start(&bus, &["body", "actions"]).await;
    let (notifier, mut choices) = notifier(&bus);

    notifier.show(notice("a")).await.unwrap();
    let shown = server.notification().await;
    server.action(shown.id + 100, "default").await;
    server.action(shown.id, "deny").await;
    server.action(shown.id, "allow").await;

    assert_eq!(choice(&mut choices).await.button.as_deref(), Some("allow"));
    assert!(choices.try_recv().is_err());
}

#[tokio::test]
async fn a_server_that_does_not_show_the_text_gets_no_buttons() {
    let bus = PrivateBus::started();
    let mut server = Server::start(&bus, &["actions"]).await;
    let (notifier, _choices) = notifier(&bus);

    notifier.show(notice("a")).await.unwrap();

    assert_eq!(server.notification().await.actions, ["default", "Open"]);
}

#[tokio::test]
async fn a_server_without_actions_gets_none() {
    let bus = PrivateBus::started();
    let mut server = Server::start(&bus, &["body"]).await;
    let (notifier, _choices) = notifier(&bus);

    notifier.show(notice("a")).await.unwrap();

    assert!(server.notification().await.actions.is_empty());
}

#[tokio::test]
async fn withdrawing_closes_the_notification_of_that_key_only() {
    let bus = PrivateBus::started();
    let mut server = Server::start(&bus, &[]).await;
    let (notifier, _choices) = notifier(&bus);

    notifier.withdraw("a").await;
    let (shown, ()) = tokio::join!(notifier.show(notice("a")), notifier.withdraw("a"));
    shown.unwrap();
    let first = server.notification().await;

    assert_eq!(server.closed().await, first.id);

    notifier.withdraw("a").await;
    notifier.withdraw("unknown").await;

    assert!(server.nothing_closed());
}

#[tokio::test]
async fn showing_fails_without_a_bus_or_server_and_works_once_both_are_there() {
    let mut bus = PrivateBus::stopped();
    let (notifier, _choices) = notifier(&bus);

    notifier.withdraw("a").await;
    assert_eq!(notifier.show(notice("a")).await, Err(NotShown::NoSession));

    bus.start();
    assert_eq!(notifier.show(notice("a")).await, Err(NotShown::NoServer));

    let mut server = Server::start(&bus, &[]).await;
    notifier.show(notice("a")).await.unwrap();

    assert_eq!(server.notification().await.title, "Orion");
}

#[tokio::test]
async fn showing_connects_again_after_the_bus_was_restarted() {
    let mut bus = PrivateBus::started();
    let mut server = Server::start(&bus, &[]).await;
    let (notifier, _choices) = notifier(&bus);
    notifier.show(notice("a")).await.unwrap();
    server.notification().await;

    bus.stop();
    bus.start();
    let mut server = Server::start(&bus, &[]).await;
    notifier.show(notice("a")).await.unwrap();

    assert_eq!(server.notification().await.replaces, 0);
}

#[tokio::test]
async fn the_ids_of_a_replaced_server_are_not_used() {
    let bus = PrivateBus::started();
    let mut old = Server::start(&bus, &[]).await;
    let (notifier, _choices) = notifier(&bus);
    notifier.show(notice("a")).await.unwrap();
    old.notification().await;

    old.leave().await;
    let mut new = Server::start(&bus, &[]).await;
    notifier.show(notice("a")).await.unwrap();

    new.notification().await;

    assert!(old.nothing_closed());
}

#[tokio::test]
async fn a_notification_sounds_or_asks_for_silence() {
    let bus = PrivateBus::started();
    let mut server = Server::start(&bus, &[]).await;
    let (notifier, _choices) = notifier(&bus);

    notifier.show(notice("a")).await.unwrap();
    let silent = server.notification().await;
    let mut loud = notice("b");
    loud.has_sound = true;
    notifier.show(loud).await.unwrap();
    let loud = server.notification().await;

    assert_eq!(silent.hint::<bool>("suppress-sound"), Some(true));
    assert_eq!(silent.hint::<String>("sound-name"), None);
    assert_eq!(
        loud.hint::<String>("sound-name").unwrap(),
        "message-new-instant"
    );
    assert_eq!(loud.hint::<bool>("suppress-sound"), None);
}

#[tokio::test]
async fn only_the_desktop_variables_are_taken_from_systemd() {
    let bus = PrivateBus::started();
    let _systemd = systemd(
        &bus,
        &[
            "WAYLAND_DISPLAY=wayland-0",
            "DISPLAY=:0",
            "XAUTHORITY=/run/example/xauthority",
            "XDG_CURRENT_DESKTOP=Example",
            "XDG_SESSION_TYPE=wayland",
            "DBUS_SESSION_BUS_ADDRESS=unix:path=/run/example/bus",
            "EXAMPLE_TOKEN=placeholder",
            "DISPLAY_NAME=atlas",
        ],
    )
    .await;
    let (notifier, _choices) = notifier(&bus);

    let variables = notifier.desktop_variables().await;

    let expected = [
        ("WAYLAND_DISPLAY", "wayland-0"),
        ("DISPLAY", ":0"),
        ("XAUTHORITY", "/run/example/xauthority"),
        ("XDG_CURRENT_DESKTOP", "Example"),
        ("XDG_SESSION_TYPE", "wayland"),
        ("DBUS_SESSION_BUS_ADDRESS", "unix:path=/run/example/bus"),
    ];
    let expected: BTreeMap<String, String> = expected
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect();
    assert_eq!(variables, expected);
}

#[tokio::test]
async fn there_are_no_desktop_variables_without_systemd() {
    let bus = PrivateBus::started();
    let (notifier, _choices) = notifier(&bus);

    assert!(notifier.desktop_variables().await.is_empty());
}

#[tokio::test]
async fn buttons_are_offered_only_for_a_title_and_text_that_are_shown_whole() {
    let bus = PrivateBus::started();
    let mut server = Server::start(&bus, &["body", "body-markup", "actions"]).await;
    let (notifier, mut choices) = notifier(&bus);
    let whole = ["default", "Open", "allow", "Allow"];
    let open_only = ["default", "Open"];

    for (title, text, expected) in [
        ("Orion", "a".repeat(240), &whole[..]),
        ("Orion", "<".repeat(240), &whole[..]),
        ("Orion", "a".repeat(241), &open_only[..]),
        ("Orion", "one\ntwo".to_owned(), &open_only[..]),
        ("Orion", "one \u{202e}two".to_owned(), &open_only[..]),
        ("Orion ", "willow".to_owned(), &open_only[..]),
    ] {
        let mut shown = notice("a");
        shown.title = title.to_owned();
        shown.text = text;

        notifier.show(shown).await.unwrap();

        assert_eq!(server.notification().await.actions, expected);
    }

    let mut cut = notice("b");
    cut.text = "a".repeat(241);
    notifier.show(cut).await.unwrap();
    let shown = server.notification().await;
    server.action(shown.id, "allow").await;
    server.action(shown.id, "default").await;

    assert_eq!(choice(&mut choices).await.button, None);
}

#[tokio::test]
async fn a_long_button_label_is_cut() {
    let bus = PrivateBus::started();
    let mut server = Server::start(&bus, &["body", "actions"]).await;
    let (notifier, _choices) = notifier(&bus);
    let mut wordy = notice("a");
    wordy.buttons[0].label = "ü".repeat(41);

    notifier.show(wordy).await.unwrap();

    assert_eq!(server.notification().await.actions[3], "ü".repeat(39) + "…");
}

#[tokio::test]
async fn signals_from_anyone_but_the_notification_server_are_ignored() {
    let bus = PrivateBus::started();
    let mut server = Server::start(&bus, &["body", "actions"]).await;
    let (notifier, mut choices) = notifier(&bus);
    notifier.show(notice("a")).await.unwrap();
    let shown = server.notification().await;

    forge_signals(&bus, &shown.client, shown.id).await;
    server.action(shown.id, "default").await;

    assert_eq!(
        choice(&mut choices).await,
        Chosen {
            key: "a".to_owned(),
            button: None,
            activation_token: None,
        }
    );
    assert!(choices.try_recv().is_err());
}
