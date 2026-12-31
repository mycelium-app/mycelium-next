#![allow(clippy::unwrap_used)]

mod support;

use gpui_kit::{TestAppContext, px};
use runtime_protocol::{
    account::SignInPage,
    id::{ChatId, GroupId, MachineId},
    import::{Request, SignIn},
    mcp::Secret,
};
use support::{NARROW, Screen, WIDE, duty};
use swarm_protocol::{
    action::{Action, Actor, Start},
    agent::{Duty, Place},
    id::AgentId,
    import::{Found, LeftOut, Part, State},
    timer::Timer,
    window::Needs,
};

fn found(name: &str, group: Option<GroupId>) -> Found {
    let atlas = Place {
        machine: MachineId::new("atlas"),
        folder: Some("/srv/harbour".into()),
    };
    Found {
        start: Start {
            agent: AgentId::generate(),
            chat: ChatId::generate(),
            name: name.into(),
            group,
            duty: Duty {
                timer: Some(Timer::Every { minutes: 120 }),
                works_on: vec![atlas],
                ..duty()
            },
            instructions: String::new(),
        },
        state: State::New,
        runs_there: true,
        left_out: vec![LeftOut {
            what: "Its rounds and results so far".into(),
            reason: "They stay in Mycelium.".into(),
        }],
    }
}

fn signed_in() -> SignIn {
    SignIn::SignedIn {
        address: "https://mycelium.example.com".into(),
    }
}

fn open(screen: &mut Screen, cx: &mut TestAppContext) {
    screen.connect(cx);
    screen.click_id("first-agent", cx);
    screen.click("Import from Mycelium", cx);
}

#[gpui_kit::test]
fn a_person_chooses_agents_and_sees_what_stays_behind(cx: &mut TestAppContext) {
    let mut screen = Screen::new(WIDE, cx);
    screen.sign_in = signed_in();
    let work = Some(screen.work);
    let agents = vec![found("Housekeeper", work), found("Release watcher", work)];
    let housekeeper = agents[0].start.agent;
    screen.in_mycelium = Ok(agents);
    open(&mut screen, cx);

    assert!(screen.sees("From: Mycelium, mycelium.example.com", cx));
    screen.click("Release watcher, Every 2 hours, atlas", cx);
    screen.click("Import 1 agent", cx);

    assert!(screen.sees("1 agent imported", cx));
    let result = "Housekeeper: Paused. It still runs in Mycelium. \
                  Left out: its rounds and results so far (They stay in Mycelium).";
    assert!(screen.sees(result, cx));
    screen.click("Done", cx);

    let Action::Import(start) = screen.confirm(cx) else {
        panic!("not an import");
    };
    assert_eq!(start.agent, housekeeper);
    assert_eq!(screen.sign_ins, []);
    assert!(screen.sees("Housekeeper, Paused", cx));
    assert!(screen.asked.is_empty());
}

#[gpui_kit::test]
fn a_person_signs_in_to_mycelium_first(cx: &mut TestAppContext) {
    let mut screen = Screen::new(NARROW, cx);
    screen.in_mycelium = Ok(vec![found("Housekeeper", None)]);
    open(&mut screen, cx);

    screen.click("Sign in", cx);
    assert!(screen.sees("Enter the address of Mycelium", cx));
    assert_eq!(screen.sign_ins, []);

    screen.sign_in = SignIn::Waiting(SignInPage {
        address: Secret::new("https://mycelium.example.com/device"),
        code: Some(Secret::new("HARB-OUR1")),
        gives_code: false,
    });
    screen.write("Address", "https://mycelium.example.com", cx);
    screen.click("Sign in", cx);
    let address = "https://mycelium.example.com".to_owned();
    assert_eq!(screen.sign_ins, [Request::SignIn { address }]);
    assert!(screen.sees("HARB-OUR1", cx));

    screen.sign_in = signed_in();
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    assert!(screen.sees("Import 1 agent", cx));
}

#[gpui_kit::test]
fn only_a_sign_in_that_has_not_finished_ends_with_the_dialog(cx: &mut TestAppContext) {
    let mut screen = Screen::new(WIDE, cx);
    screen.sign_in = SignIn::Waiting(SignInPage {
        address: Secret::new("https://mycelium.example.com/device"),
        code: None,
        gives_code: false,
    });
    open(&mut screen, cx);
    screen.click("Cancel", cx);
    assert_eq!(screen.sign_ins, [Request::CancelSignIn]);

    screen.sign_ins.clear();
    screen.sign_in = signed_in();
    screen.click_id("first-agent", cx);
    screen.click("Import from Mycelium", cx);
    screen.click("Cancel", cx);
    assert_eq!(screen.sign_ins, []);
}

#[gpui_kit::test]
fn an_agent_that_is_here_says_what_differs_and_cannot_be_chosen(cx: &mut TestAppContext) {
    let mut screen = Screen::new(WIDE, cx);
    screen.sign_in = signed_in();
    let mut here = found("Disk keeper", None);
    here.state = State::Here {
        differs: vec![Part::Duty, Part::TokenLimit],
    };
    screen.in_mycelium = Ok(vec![here]);
    open(&mut screen, cx);

    let row = "Disk keeper, Already here, with another duty and token limit";
    screen.click(row, cx);
    screen.click("Import agents", cx);
    assert!(screen.sees(row, cx));
    assert!(screen.asked.is_empty());
}

#[gpui_kit::test]
fn a_mycelium_that_is_too_old_has_to_be_updated(cx: &mut TestAppContext) {
    let mut screen = Screen::new(WIDE, cx);
    screen.sign_in = signed_in();
    screen.in_mycelium = Err(Needs::Update);
    open(&mut screen, cx);

    let reason = "This Mycelium is too old to give its agents. Update it, then sign in again.";
    assert!(screen.sees(reason, cx));
    screen.click("Sign in again", cx);
    assert!(screen.sees("Address", cx));
}

#[gpui_kit::test]
fn an_agent_that_the_server_refuses_is_not_counted(cx: &mut TestAppContext) {
    let mut screen = Screen::new(WIDE, cx);
    screen.sign_in = signed_in();
    screen.in_mycelium = Ok(vec![found("Housekeeper", None)]);
    open(&mut screen, cx);

    screen.click("Import 1 agent", cx);
    screen.refuse("This machine may not use that group.", cx);
    assert!(screen.sees("0 agents imported", cx));
    let result = "Housekeeper: This machine may not use that group.";
    assert!(screen.sees(result, cx));
}

#[gpui_kit::test]
fn the_buttons_of_a_new_agent_stay_at_the_end_in_a_narrow_window(cx: &mut TestAppContext) {
    let mut screen = Screen::new(NARROW, cx);
    screen.connect(cx);
    screen.click_id("first-agent", cx);
    let tokens = screen.starting_with("Tokens a day:", cx);
    let fields_end = screen.place(&tokens[0], cx).right();
    let button = screen.place("Create agent", cx);
    assert!((fields_end - button.right()).abs() < px(1.));
}

#[gpui_kit::test]
fn a_narrow_window_has_what_came_of_an_agent_under_its_name(cx: &mut TestAppContext) {
    let mut screen = Screen::new(NARROW, cx);
    screen.sign_in = signed_in();
    screen.in_mycelium = Ok(vec![found("Housekeeper", None)]);
    open(&mut screen, cx);

    screen.click("Import 1 agent", cx);
    let result = screen.starting_with("Housekeeper: Paused.", cx);
    let width = screen.place(&result[0], cx).size.width;
    assert!(width > NARROW / 2., "{width:?} wide");
}

#[gpui_kit::test]
fn the_duty_of_a_known_agent_is_not_imported(cx: &mut TestAppContext) {
    let mut screen = Screen::new(WIDE, cx);
    let agent = screen.start("Disk keeper", Actor::Person, None);
    screen.has_chat(agent, runtime_protocol::log::Status::Idle);
    screen.connect(cx);
    screen.click("Disk keeper, Waits for a message", cx);
    screen.click("Edit duty", cx);
    assert!(!screen.sees("Import from Mycelium", cx));
}
