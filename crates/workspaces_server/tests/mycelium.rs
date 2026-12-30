#![allow(clippy::unwrap_used)]

use std::collections::BTreeSet;

use runtime_protocol::id::Timestamp;
use serde_json::{Value, json};
use workspaces_protocol::record::{Repeats, Schedule};
use workspaces_server::mycelium::{Mycelium, Plan};

/// Monday 5 January 2026, 08:00 UTC.
const NOW: Timestamp = Timestamp(1_767_600_000_000);
const PLANNER: &str = "11111111-1111-4111-8111-111111111111";
const REVIEWER: &str = "22222222-2222-4222-8222-222222222222";
const HARBOUR: &str = "33333333-3333-4333-8333-333333333333";
const GARDEN: &str = "44444444-4444-4444-8444-444444444444";

fn assistant() -> Value {
    json!({
        "id": PLANNER, "name": "Planner", "description": null, "group_id": GARDEN,
        "builtin": null, "icon": "home", "colour": "amber", "picture": null, "pinned": false,
        "archived_at": null, "created_at": "2026-01-01T00:00:00Z", "keeps_todos": false,
        "instructions": "Plan the week.", "secrets": [], "files": [], "actions": [],
    })
}

fn schedule(number: usize, cron: &str, zone: &str) -> Value {
    json!({
        "id": format!("55555555-5555-4555-8555-{number:012}"), "prompt": "Plan the day\nIn full.",
        "cron": cron, "time_zone": zone, "each_run": "new", "paused": false,
        "assistant_id": PLANNER, "action_id": null, "model": null,
    })
}

fn setup(parts: Value) -> Value {
    let mut setup = json!({
        "groups": [], "assistants": [], "schedules": [], "projects": [],
        "machines": [
            { "id": "a", "name": "atlas", "runtime_machine": "atlas" },
            { "id": "o", "name": "Laptop", "runtime_machine": "orion" },
            { "id": "w", "name": "willow", "runtime_machine": null },
        ],
    });
    for (name, part) in parts.as_object().unwrap() {
        setup[name] = part.clone();
    }

    setup
}

fn with(mut value: Value, changes: Value) -> Value {
    for (name, change) in changes.as_object().unwrap() {
        value[name] = change.clone();
    }

    value
}

fn plan(parts: Value) -> Plan {
    let mycelium: Mycelium = serde_json::from_value(setup(parts)).unwrap();
    mycelium.plan(NOW)
}

fn schedules(all: &[(&str, &str)]) -> Vec<Schedule> {
    let known = all.iter().enumerate();
    let known: Vec<Value> = known
        .map(|(number, (cron, zone))| schedule(number, cron, zone))
        .collect();
    let plan = plan(json!({ "assistants": [assistant()], "schedules": known }));
    let schedules = plan.assistants[0].schedules.iter();
    schedules.map(|(_, schedule)| schedule.clone()).collect()
}

#[test]
fn an_assistant_keeps_its_id_its_look_and_its_group() {
    let plan = plan(json!({ "assistants": [assistant()] }));
    let planner = &plan.assistants[0];
    assert_eq!(planner.id.to_string(), PLANNER);
    assert_eq!(planner.group.unwrap().to_string(), GARDEN);
    assert_eq!(planner.record.name, "Planner");
    assert_eq!(planner.record.icon, "house");
    assert_eq!(planner.record.colour, "yellow");
    assert_eq!(planner.instructions.as_deref(), Some("Plan the week."));
    assert!(planner.notes.is_empty(), "nothing needs a person");
}

#[test]
fn a_person_reads_what_needs_them_and_what_was_left_out() {
    let known = with(
        assistant(),
        json!({
            "description": "Plans", "picture": "00ff", "keeps_todos": true,
            "secrets": ["SITE_TOKEN", "site token"],
            "files": [
                { "path": "AGENTS.md" }, { "path": "notes/standup.md" },
                { "path": "../escape.md" }, { "path": "/etc/escape" },
            ],
            "actions": [{ "id": "x" }, { "id": "y" }],
        }),
    );
    let with_model = with(schedule(1, "0 9 * * *", "UTC"), json!({ "model": "opus" }));
    let of_action = with(schedule(2, "0 9 * * *", "UTC"), json!({ "action_id": "x" }));
    let plan = plan(json!({
        "assistants": [known], "schedules": [with_model, of_action],
    }));
    let planner = &plan.assistants[0];
    assert_eq!(planner.files, ["notes/standup.md"]);
    assert_eq!(planner.secrets, BTreeSet::from(["SITE_TOKEN".to_owned()]));
    assert_eq!(
        planner.notes,
        [
            "1 schedule is paused",
            "Left out the model of 1 schedule",
            "Left out the schedule “Plan the day”, which runs an action",
            "Type in 1 secret again",
            "Left out the secret site token, because Workspaces cannot use this name",
            "Left out 2 files outside its folder",
            "Left out 2 actions",
            "Left out the picture",
            "Left out the description",
            "Left out the rule to keep a to-do list",
        ]
    );
}

#[test]
fn an_imported_schedule_is_paused_and_named_after_its_message() {
    let schedules = schedules(&[("30 9 * * 1-5", "UTC")]);
    let expected = Schedule {
        name: "Plan the day".to_owned(),
        message: "Plan the day\nIn full.".to_owned(),
        repeats: Repeats::Weekdays,
        minute: 9 * 60 + 30,
        since: NOW,
        is_paused: true,
    };
    assert_eq!(schedules, [expected]);
}

#[test]
fn a_schedule_comes_only_if_it_runs_at_the_same_times_here() {
    let fits = [
        ("5 * * * *", "Europe/London", Repeats::Hourly, 5),
        ("5 * * * *", "Asia/Kolkata", Repeats::Hourly, 35),
        ("0 9 * * *", "UTC", Repeats::Daily, 540),
        ("0 9 * * *", "Asia/Tokyo", Repeats::Daily, 0),
        ("0 9 * * 0", "UTC", Repeats::Weekly(6), 540),
        ("0 9 * * 7", "UTC", Repeats::Weekly(6), 540),
        ("0 9 * * 1", "UTC", Repeats::Weekly(0), 540),
        ("0 8 * * 1", "Asia/Tokyo", Repeats::Weekly(6), 23 * 60),
        ("0 9 28 * *", "UTC", Repeats::Monthly(28), 540),
    ];
    for (cron, zone, repeats, minute) in fits {
        let schedules = schedules(&[(cron, zone)]);
        let found = schedules.first().map(|it| (it.repeats, it.minute));
        assert_eq!(found, Some((repeats, minute)), "{cron} in {zone}");
    }

    let others = [
        ("0 8 * * 1-5", "Asia/Tokyo"),
        ("0 8 1 * *", "Asia/Tokyo"),
        ("0 9 31 * *", "UTC"),
        ("0 9 1 * 1", "UTC"),
        ("0 9 * 6 *", "UTC"),
        ("0 9,17 * * *", "UTC"),
        ("*/15 * * * *", "UTC"),
        ("0 24 * * *", "UTC"),
        ("0 9 * * *", "Nowhere/Land"),
        ("@daily", "UTC"),
    ];
    for (cron, zone) in others {
        assert_eq!(schedules(&[(cron, zone)]), [], "{cron} in {zone}");
    }
}

#[test]
fn a_schedule_in_a_zone_with_summer_time_keeps_to_utc_as_it_is_now() {
    let schedules = [
        with(
            schedule(1, "0 9 * * 1-5", "Europe/London"),
            json!({ "prompt": "Morning" }),
        ),
        with(
            schedule(2, "30 23 * * 5", "America/New_York"),
            json!({ "prompt": "Evening" }),
        ),
        with(
            schedule(3, "30 23 * * 1-5", "America/New_York"),
            json!({ "prompt": "Nights" }),
        ),
    ];
    let plan = plan(json!({ "assistants": [assistant()], "schedules": schedules }));
    let planner = &plan.assistants[0];
    let schedules = planner.schedules.iter();
    let times: Vec<_> = schedules
        .map(|(_, schedule)| (schedule.repeats, schedule.minute))
        .collect();
    assert_eq!(
        times,
        [
            (Repeats::Weekdays, 9 * 60),
            (Repeats::Weekly(5), 4 * 60 + 30),
        ]
    );
    assert_eq!(
        planner.notes,
        [
            "2 schedules are paused",
            "“Morning” runs at 09:00 UTC all year, also in summer time",
            "“Evening” runs at 04:30 UTC all year, also in summer time",
            "Left out the schedule “Nights”, whose times cannot be set in Workspaces",
        ]
    );
}

#[test]
fn a_text_too_large_for_a_record_is_left_out() {
    let long = "a".repeat(64 * 1024);
    let known = with(assistant(), json!({ "instructions": long }));
    let schedule = with(schedule(1, "0 9 * * *", "UTC"), json!({ "prompt": long }));
    let plan = plan(json!({ "assistants": [known], "schedules": [schedule] }));
    let planner = &plan.assistants[0];
    assert_eq!(planner.instructions, None);
    assert!(planner.schedules.is_empty());
    let sizes = planner.notes.iter().filter(|note| note.contains("64 KB"));
    assert_eq!(sizes.count(), 2);
}

#[test]
fn a_project_has_its_folder_on_each_machine_that_is_here_too() {
    let checkouts = [
        ("a", "/work/harbour"),
        ("a", "/work/harbour-2"),
        ("o", "/home/sam/harbour"),
        ("w", "/work/harbour"),
    ];
    let checkouts = checkouts.map(|(id, path)| json!({ "machine_id": id, "path": path }));
    let project = json!({
        "id": HARBOUR, "name": "Harbour", "group_id": null, "archived_at": null,
        "checkouts": checkouts,
    });
    let plan = plan(json!({ "projects": [project] }));
    let harbour = &plan.projects[0];
    let folders = harbour.folders.iter();
    let folders: Vec<_> = folders
        .map(|folder| (folder.machine_name.as_str(), folder.path.as_str()))
        .collect();
    assert_eq!(
        folders,
        [("atlas", "/work/harbour"), ("Laptop", "/home/sam/harbour")]
    );
    assert_eq!(
        harbour.notes,
        [
            "Left out /work/harbour-2 on atlas, because a project has one folder on a machine",
            "Left out the folder on willow, which is no machine here",
        ]
    );
}

#[test]
fn what_cannot_be_chosen_is_counted() {
    let archived = with(
        assistant(),
        json!({ "id": REVIEWER, "archived_at": "2026-01-02T00:00:00Z" }),
    );
    let of_chat = |number| {
        let known = schedule(number, "0 9 * * *", "UTC");
        with(known, json!({ "assistant_id": null }))
    };
    let plan = plan(json!({
        "assistants": [assistant(), archived], "schedules": [of_chat(1), of_chat(2)],
    }));
    assert_eq!(plan.assistants.len(), 1);
    assert_eq!(
        plan.left_out,
        [
            "Left out 1 archived assistant",
            "Left out 2 schedules of chats that are no assistants",
        ]
    );
}

#[test]
fn a_person_sees_which_ones_are_here_already() {
    let other = with(assistant(), json!({ "id": REVIEWER, "name": "Reviewer" }));
    let plan = plan(json!({ "assistants": [assistant(), other] }));
    let here = BTreeSet::from([PLANNER.parse().unwrap()]);
    let found = plan.found(&here, &BTreeSet::new());
    let found = found.assistants.iter();
    let found: Vec<_> = found.map(|it| (it.name.as_str(), it.is_here)).collect();
    assert_eq!(found, [("Planner", true), ("Reviewer", false)]);
}
