#![allow(clippy::unwrap_used)]

mod support;

use gpui_kit::{Pixels, TestAppContext, px};
use runtime_protocol::{
    app::ChannelId,
    command::{ChatSummary, Command, FromServer},
    id::{ChatId, HarnessId, Tag, Timestamp},
    log::{ChatFolder, Status},
};
use support::{NOW, World, workspace};
use ui_appearance::TextSize;
use workspaces_protocol::{
    ASSISTANT_TAG,
    message::{SecretValue, ToWindow, What},
    record::{
        Assistant, AssistantId, Item, Key, Repeats, Schedule, ScheduleId, Secret, Step, StepState,
        Work, Workflow, WorkflowId, WorkflowState, Workspace,
    },
};

const WIDE: Pixels = px(1280.);
const HOUR: u64 = 3_600_000;

fn assistant(name: &str) -> Assistant {
    Assistant {
        name: name.to_owned(),
        icon: "star".to_owned(),
        colour: "yellow".to_owned(),
        route: None,
        machine: None,
        created_at: Timestamp(NOW - 2 * HOUR),
        new_chat: None,
    }
}

/// The chat of the assistant, once it has started.
fn chat_of(id: AssistantId, status: Status) -> ChatSummary {
    let mut chat = workspace("Release captain", "/", status, 5);
    chat.chat = id.first_chat();
    chat.folder = ChatFolder::Throwaway;
    chat.tags.insert(Tag::new(ASSISTANT_TAG));
    chat
}

/// A window that knows one assistant, whose chat has started.
fn world(items: Vec<(Key, Item)>) -> (World, AssistantId) {
    let id = AssistantId::generate();
    let mut world = World::new(vec![chat_of(id, Status::Idle)]);
    let known = Item::Assistant(assistant("Release captain"));
    world.records = vec![(None, Key::Assistant(id), known)];
    let items = items.into_iter().map(|(key, item)| (None, key, item));
    world.records.extend(items);
    (world, id)
}

fn open(world: &mut World, cx: &mut TestAppContext) {
    world.open(WIDE, cx);
    world.click("Release captain, 5m", cx);
}

fn whats(world: &World) -> Vec<What> {
    let changes = world.changes().into_iter();
    changes.map(|change| change.what).collect()
}

fn step(key: &str, title: &str, work: Work, state: StepState) -> Step {
    Step {
        key: key.to_owned(),
        title: title.to_owned(),
        work,
        after: Vec::new(),
        state,
    }
}

fn workflow(chat: ChatId, state: WorkflowState, steps: Vec<Step>) -> (WorkflowId, Item) {
    let workflow = Workflow {
        title: "Release harbour 2.4".to_owned(),
        proposed_by: chat,
        at: Timestamp(NOW),
        state,
        steps,
    };
    (WorkflowId::generate(), Item::Workflow(workflow))
}

#[gpui_kit::test]
fn a_new_assistant_is_saved_and_opened_with_its_instructions(cx: &mut TestAppContext) {
    let mut world = World::new(Vec::new());
    world.open(WIDE, cx);
    world.click("New assistant", cx);
    world.click("Create assistant", cx);
    assert!(world.sees("Enter a name", cx));
    assert!(world.changes().is_empty());

    world.type_text("Librarian", cx);
    world.click("Instructions", cx);
    world.type_text("Keep the documentation up to date.", cx);
    world.click("Create assistant", cx);
    let whats = whats(&world);
    let [
        What::SaveAssistant { assistant, look },
        What::SaveInstructions { text, .. },
    ] = whats.as_slice()
    else {
        panic!("{whats:?}");
    };
    assert_eq!(look.name, "Librarian");
    assert_eq!(text, "Keep the documentation up to date.");
    assert!(world.sees("More for Librarian", cx));
    assert_eq!(world.starts, [assistant.first_chat()]);

    world.click("Show all assistants", cx);
    world.click("New assistant", cx);
    assert!(!world.sees("Librarian", cx), "the form starts empty");
}

#[gpui_kit::test]
fn a_message_to_an_assistant_that_was_never_used_is_sent_once_its_chat_starts(
    cx: &mut TestAppContext,
) {
    let (mut world, id) = world(Vec::new());
    world.list.clear();
    world.open(WIDE, cx);
    world.click("Release captain, 2h", cx);
    assert_eq!(world.starts, [id.first_chat()]);
    world.type_text("Get harbour ready", cx);
    world.press("enter", cx);
    let is_sent = |command: &Command| matches!(command, Command::SendPrompt { .. });
    assert!(!world.commands.iter().any(is_sent));

    world.receive(FromServer::ChatChanged(chat_of(id, Status::Idle)));
    world.settle(cx);
    assert!(world.commands.iter().any(is_sent));
    assert_eq!(world.starts.len(), 1);
}

#[gpui_kit::test]
fn what_is_written_to_an_assistant_goes_along_to_its_new_chat(cx: &mut TestAppContext) {
    let (mut world, id) = world(Vec::new());
    world.list.clear();
    world.open(WIDE, cx);
    world.click("Release captain, 2h", cx);
    world.type_text("Get harbour ready", cx);
    world.press("enter", cx);
    world.type_text("And tell Alex", cx);

    let new_chat = ChatId::generate();
    let known = Assistant {
        new_chat: Some(new_chat),
        ..assistant("Release captain")
    };
    let item = ToWindow::Item {
        group: None,
        key: Key::Assistant(id),
        item: Item::Assistant(known),
    };
    world.say(ChannelId(1), &item);
    world.settle(cx);
    let mut started = chat_of(id, Status::Idle);
    started.chat = new_chat;
    world.receive(FromServer::ChatChanged(started));
    world.settle(cx);

    let sent = world.commands.iter().filter_map(|command| match command {
        Command::SendPrompt { chat, .. } => Some(*chat),
        _ => None,
    });
    assert_eq!(sent.collect::<Vec<_>>(), [new_chat]);
    assert!(world.sees("More for Release captain", cx));

    world.press("enter", cx);
    let last = world
        .commands
        .iter()
        .rev()
        .find_map(|command| match command {
            Command::SendPrompt { chat, content, .. } => Some((*chat, content.as_str())),
            _ => None,
        });
    let (chat, content) = last.unwrap();
    assert_eq!(chat, new_chat);
    assert!(content.contains("And tell Alex"));
}

#[gpui_kit::test]
fn what_is_not_sent_yet_stays_when_the_open_chat_of_an_assistant_is_replaced(
    cx: &mut TestAppContext,
) {
    let (mut world, id) = world(Vec::new());
    open(&mut world, cx);
    world.type_text("And tell Alex", cx);
    let gone = FromServer::ChatGone {
        chat: id.first_chat(),
    };
    world.receive(gone);
    world.settle(cx);

    let new_chat = ChatId::generate();
    let known = Assistant {
        new_chat: Some(new_chat),
        ..assistant("Release captain")
    };
    let item = ToWindow::Item {
        group: None,
        key: Key::Assistant(id),
        item: Item::Assistant(known),
    };
    world.say(ChannelId(1), &item);
    let mut started = chat_of(id, Status::Idle);
    started.chat = new_chat;
    world.receive(FromServer::ChatChanged(started));
    world.settle(cx);
    world.click("Release captain, 5m", cx);
    world.press("enter", cx);

    let sent = world.commands.iter().find_map(|command| match command {
        Command::SendPrompt { chat, content, .. } => Some((*chat, content.as_str())),
        _ => None,
    });
    let (chat, content) = sent.unwrap();
    assert_eq!(chat, new_chat);
    assert!(content.contains("And tell Alex"));
}

#[gpui_kit::test]
fn a_schedule_is_made_and_changed(cx: &mut TestAppContext) {
    let (mut world, id) = world(Vec::new());
    let schedule = Schedule {
        name: "Draft release notes".to_owned(),
        message: "Draft the notes".to_owned(),
        repeats: Repeats::Monthly(1),
        minute: 540,
        since: Timestamp(NOW),
        is_paused: true,
    };
    let known = ScheduleId::generate();
    let key = Key::Schedule(id, known);
    world.records.push((None, key, Item::Schedule(schedule)));
    open(&mut world, cx);
    world.click("Schedules", cx);
    world.click("New schedule", cx);
    world.type_text("Check what is left", cx);
    world.click("Save", cx);
    assert!(world.sees("Enter the message to send", cx));
    world.type_text("List what is left", cx);
    world.click("Save", cx);
    let last = whats(&world).pop().unwrap();
    let What::SaveSchedule { to, .. } = last else {
        panic!("{last:?}");
    };
    assert_eq!(to.name, "Check what is left");
    assert_eq!(to.message, "List what is left");
    assert_eq!((to.repeats, to.minute), (Repeats::Weekdays, 540));
    assert!(world.sees("Check what is left, Weekdays at 09:00 UTC", cx));

    world.click(
        "Draft release notes, First day of each month at 09:00 UTC, paused",
        cx,
    );
    world.click("Save", cx);
    let last = whats(&world).pop().unwrap();
    let What::SaveSchedule { schedule, to, .. } = last else {
        panic!("{last:?}");
    };
    assert_eq!(schedule, known);
    assert_eq!(to.message, "Draft the notes");
    assert!(to.is_paused, "a change does not start it");

    world.click(
        "Draft release notes, First day of each month at 09:00 UTC, paused",
        cx,
    );
    world.click("Paused", cx);
    world.click("Save", cx);
    let started = "Draft release notes, First day of each month at 09:00 UTC";
    assert!(world.sees(started, cx));
}

#[gpui_kit::test]
fn a_secret_that_an_assistant_asked_for_is_typed_in_its_chat(cx: &mut TestAppContext) {
    let (mut world, id) = world(Vec::new());
    let wanted = Secret::Wanted {
        reason: "To publish the site".to_owned(),
        at: Timestamp(NOW),
    };
    let key = Key::Secret(id, "SITE_TOKEN".to_owned());
    world.records.push((None, key, Item::Secret(wanted)));
    world.open(WIDE, cx);
    world.click("Release captain, Needs input", cx);
    assert!(world.sees("Release captain needs SITE_TOKEN", cx));
    world.click("Save", cx);
    assert!(world.sees("Enter the value of SITE_TOKEN", cx));
    world.click("SITE_TOKEN", cx);
    world.type_text("example-token", cx);
    world.click("Save", cx);
    let saved = What::SaveSecret {
        assistant: id,
        name: "SITE_TOKEN".to_owned(),
        value: SecretValue("example-token".to_owned()),
    };
    assert_eq!(whats(&world), [saved]);
    assert!(!world.sees("Release captain needs SITE_TOKEN", cx));
}

#[gpui_kit::test]
fn the_chat_names_a_saved_secret_that_keeps_its_agent_from_starting(cx: &mut TestAppContext) {
    let refused = "The agent cannot start with the secret OPENAI_API_KEY";
    let (mut world, id) = world(Vec::new());
    for name in ["OPENAI_API_KEY", "SITE_TOKEN"] {
        let saved = Item::Secret(Secret::Saved { at: Timestamp(NOW) });
        let key = Key::Secret(id, name.to_owned());
        world.records.push((None, key, saved));
    }

    let on = |agent: &str| ChatSummary {
        agent: Some(HarnessId::new(agent)),
        ..chat_of(id, Status::Idle)
    };
    world.list = vec![on("codex")];
    open(&mut world, cx);
    assert!(world.sees(refused, cx));
    assert!(!world.sees("The agent cannot start with the secret SITE_TOKEN", cx));

    world.receive(FromServer::ChatChanged(on("claude")));
    world.settle(cx);
    assert!(!world.sees(refused, cx));
}

#[gpui_kit::test]
fn a_proposed_workflow_is_started_from_the_chat(cx: &mut TestAppContext) {
    let (mut world, id) = world(Vec::new());
    let steps = vec![step("notes", "Approve", Work::Approval, StepState::Waiting)];
    let (workflow, item) = workflow(id.first_chat(), WorkflowState::Proposed, steps);
    world.records.push((None, Key::Workflow(workflow), item));
    world.open(WIDE, cx);
    world.click("Release captain, Needs input", cx);
    assert!(world.sees("Start this workflow?", cx));
    assert!(world.sees("1. You approve", cx));
    world.click("Start", cx);
    assert_eq!(whats(&world), [What::StartWorkflow { workflow }]);
    assert!(!world.sees("Start this workflow?", cx));
}

#[gpui_kit::test]
fn a_step_that_waits_for_the_person_is_approved_beside_the_chat(cx: &mut TestAppContext) {
    let (mut world, id) = world(Vec::new());
    let asking = StepState::Running {
        chat: None,
        since: Timestamp(NOW),
    };
    let steps = vec![step("approve", "Approve the notes", Work::Approval, asking)];
    let (workflow, item) = workflow(id.first_chat(), WorkflowState::Running, steps);
    world.records.push((None, Key::Workflow(workflow), item));
    world.open(WIDE, cx);
    world.click("Release captain, Needs input", cx);
    world.click("Approve", cx);
    let approved = What::ApproveStep {
        workflow,
        step: "approve".to_owned(),
    };
    assert_eq!(whats(&world), [approved]);
    assert!(world.sees("Approve the notes, Approved", cx));
}

#[gpui_kit::test]
fn a_workspace_that_the_assistant_started_opens_from_its_work(cx: &mut TestAppContext) {
    let (mut world, id) = world(Vec::new());
    let started = workspace("Retry failed webhooks", "/code/harbour", Status::Working, 1);
    let chat = started.chat;
    world.list.push(started);
    let kept = Workspace {
        started_by: Some(id.first_chat()),
        ..Workspace::default()
    };
    let kept = (None, Key::Workspace(chat), Item::Workspace(kept));
    world.records.push(kept);
    open(&mut world, cx);
    world.click("Retry failed webhooks, harbour, Working", cx);
    assert!(world.sees("More for this workspace", cx));
}

#[gpui_kit::test]
fn instructions_that_are_not_saved_go_back(cx: &mut TestAppContext) {
    let (mut world, id) = world(Vec::new());
    let text = Item::Instructions("Never tag a release.".to_owned());
    world.records.push((None, Key::Instructions(id), text));
    open(&mut world, cx);
    world.click("Instructions", cx);
    world.act(cx, |window, cx| {
        use gpui_kit::test::{TestQueryExt, TestWindowExt};
        let fields = window.find_all_by_label("Instructions");
        let field = fields.last().unwrap().bounds().center();
        window.drag(field, field, cx);
    });
    world.type_text("Wait. ", cx);
    world.click("Cancel", cx);
    world.click("Save", cx);
    let saved = What::SaveInstructions {
        assistant: id,
        text: "Never tag a release.".to_owned(),
    };
    assert_eq!(whats(&world), [saved]);
}

#[gpui_kit::test]
fn a_deleted_assistant_leaves_the_window(cx: &mut TestAppContext) {
    let (mut world, id) = world(Vec::new());
    open(&mut world, cx);
    world.click("More for Release captain", cx);
    world.click("Delete", cx);
    world.click("Delete", cx);
    assert_eq!(whats(&world), [What::DeleteAssistant { assistant: id }]);
    assert!(world.sees("New assistant", cx));
    assert!(!world.sees("More for Release captain", cx));
}

#[gpui_kit::test]
fn every_part_of_an_assistant_fits_beside_the_buttons_of_the_window(cx: &mut TestAppContext) {
    let (mut world, _) = world(Vec::new());
    open(&mut world, cx);
    let larger = TextSize::ExtraLarge;
    cx.update(|cx| ui_appearance::change(cx, |chosen| chosen.text_size = larger));
    let end = world.draw_window_buttons(cx);
    let parts = [
        "Work",
        "Schedules",
        "Files",
        "Secrets",
        "Instructions",
        "Close side panel",
    ];
    assert_eq!(world.cut_off(&parts, end, cx), [""; 0]);
}

#[gpui_kit::test]
fn a_narrow_window_opens_every_part_of_an_assistant(cx: &mut TestAppContext) {
    const NARROW: Pixels = px(360.);
    let (mut world, _) = world(Vec::new());
    world.open(NARROW, cx);
    world.click("Show sidebar", cx);
    world.click("Release captain, 5m", cx);
    let header = ["More for Release captain", "Show side panel"];
    assert_eq!(world.cut_off(&header, NARROW, cx), [""; 0]);

    world.click("Show side panel", cx);
    let panel = ["Part: Work", "Close side panel"];
    assert_eq!(world.cut_off(&panel, NARROW, cx), [""; 0]);

    world.click("Part: Work", cx);
    world.click("Instructions", cx);
    let panel = ["Part: Instructions", "Close side panel", "Save"];
    assert_eq!(world.cut_off(&panel, NARROW, cx), [""; 0]);
}
