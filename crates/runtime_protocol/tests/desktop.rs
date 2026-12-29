#![allow(clippy::unwrap_used)]

use runtime_protocol::{
    app,
    desktop::{Command, Event, Input, Request, State},
    mcp::Secret,
};
use serde_json::{from_str, json, to_value};

#[test]
fn viewers_receive_the_missing_program_names() {
    let state = State::Missing(vec!["wayvnc".into()]);

    assert_eq!(to_value(state).unwrap(), json!({"missing": ["wayvnc"]}));
}

#[test]
fn taking_control_and_returning_it_are_distinct_commands() {
    assert_eq!(
        from_str::<Command>(r#""take_over""#).unwrap(),
        Command::TakeOver
    );
    assert_eq!(
        from_str::<Command>(r#""hand_back""#).unwrap(),
        Command::HandBack
    );
}

#[test]
fn input_cannot_claim_control_of_a_session() {
    let key = r#"{"key":{"keysym":65,"down":true,"has_control":true}}"#;

    assert!(from_str::<Input>(key).is_err());
}

#[test]
fn pointer_coordinates_and_button_mask_survive_transmission() {
    let pointer = Input::Pointer {
        x: 1280,
        y: 720,
        buttons: 5,
    };
    let message = serde_json::to_string(&pointer).unwrap();

    assert_eq!(from_str::<Input>(&message).unwrap(), pointer);
}

#[test]
fn an_existing_machine_keeps_its_settings_until_vnc_is_enabled() {
    let original = json!({"name":"atlas","role":"worker","can_change_settings":false});
    let mut machine: runtime_protocol::settings::Machine =
        serde_json::from_value(original.clone()).unwrap();

    assert!(!machine.vnc);
    assert_eq!(to_value(&machine).unwrap(), original);
    machine.vnc = true;
    assert_eq!(to_value(machine).unwrap()["vnc"], true);
}

#[test]
fn a_viewer_can_see_takeover_without_having_control() {
    let event = Event::State {
        state: State::TakenOver,
        has_control: false,
    };

    assert_eq!(
        to_value(event).unwrap(),
        json!({"state":{"state":"taken_over","has_control":false}})
    );
}

#[test]
fn a_control_request_carries_no_viewer_identity() {
    let request = Request::Command(Command::TakeOver);

    assert_eq!(to_value(request).unwrap(), json!({"command":"take_over"}));
}

#[test]
fn the_app_can_attach_without_repeating_the_chat_or_exposing_the_ticket_in_debug_output() {
    let ticket = Secret::new("example-ticket");
    let reply = app::Reply::DesktopTicket {
        ticket: ticket.clone(),
    };
    let attach = app::Command::AttachDesktop { ticket };

    assert!(!format!("{reply:?}").contains("example-ticket"));
    assert!(!format!("{attach:?}").contains("example-ticket"));
    assert_eq!(
        to_value(reply).unwrap(),
        json!({"desktop_ticket":{"ticket":"example-ticket"}})
    );
    assert_eq!(
        to_value(attach).unwrap(),
        json!({"attach_desktop":{"ticket":"example-ticket"}})
    );
}
