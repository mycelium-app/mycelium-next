#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;

use runtime_protocol::{
    app::Scope,
    id::{ChatId, GroupId, MachineId, Timestamp},
    raw::RawJson,
};
use workspaces_protocol::{
    message::SecretValue,
    record::{
        Assistant, AssistantId, Item, Key, Project, ProjectId, Repeats, Schedule, ScheduleId, Step,
        StepState, Work, Workflow, WorkflowId, WorkflowState,
    },
};

#[test]
fn every_key_is_read_back_from_its_address() {
    let chat = ChatId::generate();
    let assistant = AssistantId::generate();
    let schedule = ScheduleId::generate();
    let keys = [
        Key::Workspace(chat),
        Key::Todos(chat),
        Key::Goal(chat),
        Key::Flag(chat),
        Key::Walkthrough(chat),
        Key::Assistant(assistant),
        Key::Instructions(assistant),
        Key::Environment(assistant),
        Key::Secret(assistant, "SITE_TOKEN".to_owned()),
        Key::Schedule(assistant, schedule),
        Key::Run(schedule, Timestamp(1_766_998_800_000)),
        Key::Workflow(WorkflowId::generate()),
        Key::Project(ProjectId::generate()),
        Key::Artefacts(MachineId::new("a+b/c=")),
    ];
    let group = Some(GroupId::generate());

    for key in keys {
        let address = key.address(group);

        assert_eq!(address.scope, Scope::Group(group));
        assert!(address.key.len() <= 200, "{}", address.key);
        assert_eq!(Key::parse(&address.key), Some(key));
    }
}

#[test]
fn a_key_of_a_newer_version_is_left_alone() {
    assert_eq!(Key::parse("skills/one"), None);
    assert_eq!(Key::parse("todos/not-a-chat"), None);
}

#[test]
fn a_window_gets_no_secret_values() {
    let value = RawJson::parse(r#"{"SITE_TOKEN":"hidden"}"#.to_owned()).unwrap();
    let keys = [
        Key::Environment(AssistantId::generate()),
        Key::Artefacts(MachineId::new("atlas")),
    ];

    for key in keys {
        assert_eq!(Item::read(&key, &value).unwrap(), None);
    }

    assert!(!format!("{:?}", SecretValue("hidden".to_owned())).contains("hidden"));
}

#[test]
fn a_window_hears_of_an_old_sign_in_only_by_its_mark() {
    let key = Key::Artefacts(MachineId::new("atlas"));
    let mark = RawJson::parse("true".to_owned()).unwrap();
    assert_eq!(
        Item::read(&key, &mark).unwrap(),
        Some(Item::HadArtefactsSignIn)
    );

    for other in [
        "false",
        r#""old-token""#,
        r#"{"token":"old-token"}"#,
        "null",
    ] {
        let value = RawJson::parse(other.to_owned()).unwrap();
        assert_eq!(Item::read(&key, &value).unwrap(), None, "{other}");
    }
}

#[test]
fn an_assistant_changes_its_form_only_once_it_has_a_new_chat() {
    let id = AssistantId::generate();
    let before = r#"{"name":"Release captain","icon":"rocket","colour":"violet","route":null,"machine":"orion","created_at":5}"#;
    let before = RawJson::parse(before.to_owned()).unwrap();

    let assistant: Assistant = before.read().unwrap();
    assert_eq!(assistant.chat(id), id.first_chat());
    assert_eq!(RawJson::of(&assistant).unwrap(), before);

    let new_chat = ChatId::generate();
    let assistant = Assistant {
        new_chat: Some(new_chat),
        ..assistant
    };
    let saved = RawJson::of(&assistant).unwrap();
    let read: Assistant = saved.read().unwrap();
    assert_eq!(read, assistant);
    assert_eq!(read.chat(id), new_chat);
    let fields: BTreeMap<String, RawJson> = saved.read().unwrap();
    assert!(
        !fields.contains_key("name"),
        "an older version cannot read it"
    );
}

#[test]
fn an_older_version_cannot_read_a_paused_schedule() {
    let running = r#"{"name":"Morning check","message":"Look at the queue","repeats":"daily","minute":510,"since":5}"#;
    let running = RawJson::parse(running.to_owned()).unwrap();

    let schedule: Schedule = running.read().unwrap();
    assert!(!schedule.is_paused);
    assert_eq!(schedule.repeats, Repeats::Daily);
    assert_eq!(RawJson::of(&schedule).unwrap(), running);

    let schedule = Schedule {
        is_paused: true,
        ..schedule
    };
    let saved = RawJson::of(&schedule).unwrap();
    assert_eq!(saved.read::<Schedule>().unwrap(), schedule);
    let fields: BTreeMap<String, RawJson> = saved.read().unwrap();
    assert!(
        !fields.contains_key("name"),
        "an older version cannot read it"
    );
}

#[test]
fn a_project_has_a_folder_for_each_machine() {
    let project = Project {
        name: "harbour".to_owned(),
        folders: BTreeMap::from([
            (MachineId::new("atlas"), "/home/sam/harbour".to_owned()),
            (MachineId::new("orion"), "/srv/harbour".to_owned()),
        ]),
    };
    let saved = RawJson::of(&project).unwrap();

    let item = Item::read(&Key::Project(ProjectId::generate()), &saved).unwrap();

    assert_eq!(item, Some(Item::Project(project)));
}

#[test]
fn a_workspace_without_newer_fields_can_be_read() {
    let value = RawJson::parse("{}".to_owned()).unwrap();

    let item = Item::read(&Key::Workspace(ChatId::generate()), &value).unwrap();

    assert_eq!(item, Some(Item::Workspace(Default::default())));
}

fn step(key: &str, after: &[&str]) -> Step {
    Step {
        key: key.to_owned(),
        title: key.to_owned(),
        work: Work::Approval,
        after: after.iter().map(|key| (*key).to_owned()).collect(),
        state: StepState::Waiting,
    }
}

fn release() -> Workflow {
    Workflow {
        title: "Release harbour 2.4".to_owned(),
        proposed_by: ChatId::generate(),
        state: WorkflowState::Running,
        steps: vec![
            step("notes", &[]),
            step("facts", &["notes"]),
            step("english", &["notes"]),
            step("tag", &["facts", "english"]),
        ],
        at: Timestamp(0),
    }
}

fn finish(workflow: &mut Workflow, step: usize) {
    workflow.steps[step].state = StepState::Done {
        chat: None,
        took_ms: 1,
    };
}

#[test]
fn steps_start_once_everything_before_them_is_done() {
    let mut workflow = release();
    assert_eq!(workflow.ready(), [0]);

    finish(&mut workflow, 0);
    assert_eq!(workflow.ready(), [1, 2]);

    finish(&mut workflow, 1);
    assert_eq!(workflow.ready(), [2]);

    finish(&mut workflow, 2);
    assert_eq!(workflow.ready(), [3]);
}

#[test]
fn steps_that_run_together_have_the_same_level() {
    assert_eq!(release().levels(), [0, 1, 1, 2]);
}

#[test]
fn a_workflow_that_could_never_finish_is_refused() {
    let mut workflow = release();
    assert_eq!(workflow.problem(), None);

    workflow.steps[0].after = vec!["tag".to_owned()];
    assert!(workflow.problem().unwrap().contains("list tag before it"));

    workflow.steps = vec![step("notes", &[]), step("notes", &[])];
    assert_eq!(workflow.problem().unwrap(), "Two steps have the key notes");

    workflow.steps = Vec::new();
    assert_eq!(workflow.problem().unwrap(), "Give at least one step");
}
