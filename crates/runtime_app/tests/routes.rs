#![allow(clippy::unwrap_used)]

use runtime_app::routes::{Place, Target, insert, relocate, remove, stop_sharing};
use runtime_protocol::{
    id::{AccountId, HarnessId, ModelId},
    settings::{Route, RouteChoice, RouteStep},
};

/// "a bc" is a step with `a`, and then one that `b` and `c` share.
fn route(steps: &str) -> Route {
    let account = "00000000-0000-7000-8000-000000000000";
    let account: AccountId = serde_json::from_value(account.into()).unwrap();
    let choice = |model: char| RouteChoice {
        harness: HarnessId::new("claude"),
        model: ModelId::new(model.to_string()),
        account,
        effort: None,
    };
    let steps = steps.split(' ').map(|step| RouteStep {
        choices: step.chars().map(choice).collect(),
    });
    Route {
        name: "Coding".to_owned(),
        steps: steps.collect(),
    }
}

fn place(step: usize, choice: usize) -> Place {
    Place { step, choice }
}

#[test]
fn a_choice_goes_where_it_was_dropped() {
    let cases = [
        ("a b c", place(0, 0), Target::Before(3), "b c a"),
        ("a b c", place(2, 0), Target::Before(0), "c a b"),
        ("a b c", place(0, 0), Target::Before(1), "a b c"),
        ("a b c", place(0, 0), Target::With(2), "b ca"),
        ("a b c", place(2, 0), Target::With(0), "ac b"),
        ("ab c", place(0, 0), Target::Before(1), "b a c"),
        ("ab c", place(0, 1), Target::Before(0), "b a c"),
        ("ab c", place(0, 1), Target::With(1), "a cb"),
        ("ab c", place(0, 1), Target::With(0), "ab c"),
        ("a b", place(5, 0), Target::Before(0), "a b"),
    ];
    for (before, from, to, after) in cases {
        let mut moved = route(before);
        relocate(&mut moved, from, to);
        assert_eq!(moved, route(after), "{before}: {from:?} to {to:?}");
    }
}

#[test]
fn a_step_goes_with_its_last_choice() {
    let mut left = route("a bc");
    remove(&mut left, place(1, 0));
    assert_eq!(left, route("a c"));
    remove(&mut left, place(0, 0));
    assert_eq!(left, route("c"));
}

#[test]
fn a_shared_step_becomes_steps_in_the_same_order() {
    let mut shared = route("a bcd e");
    stop_sharing(&mut shared, 1);
    assert_eq!(shared, route("a b c d e"));
}

#[test]
fn a_choice_can_be_added_after_the_last_step() {
    let mut longer = route("a");
    let added = route("b").steps.remove(0).choices.remove(0);
    insert(&mut longer, added, Target::Before(1));
    assert_eq!(longer, route("a b"));
}
