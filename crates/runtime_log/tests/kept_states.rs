#![allow(clippy::unwrap_used)]

mod support;

use std::{fs, path::Path, str::FromStr};

use runtime_protocol::{
    app::{Address, AgentInputs, Scope},
    git::Repository,
    id::{AppId, ChatId, GitToolId, GroupId, MachineId, McpServerId, PromptId, RouteId, Term},
    log::{
        AppNoted, ArchiveChanged, ChatCreated, ChatFolder, ChatLeaving, ChatNotShortened, Event,
        ExitCause, GitOutOfReach, ImagesLeftOut, InputsGiven, LimitsChanged, MoveReason,
        NotEnforced, PlaceChanged, PromptWithdrawn, RepositoryChosen, RepositoryCloned,
        RouteChanged, StopRequested, SummaryWritten, TagsChanged, ToolAllowed, TurnOutcome,
        TurnStarted, WithdrawnBy,
    },
    settings::{GroupPolicy, LimitChoices, PlaceChoice},
};
use serde_json::json;
use support::*;

fn id<T: FromStr<Err: std::fmt::Debug>>(number: u32) -> T {
    let text = format!("0198a000-0000-7000-8000-{number:012}");
    text.parse().unwrap()
}

fn first() -> ChatCreated {
    ChatCreated {
        group: Some(id::<GroupId>(1)),
        folder: ChatFolder::Chosen("/work/atlas".to_owned()),
        route: Some(id::<RouteId>(2)),
        limits: LimitChoices {
            web_search: Some(false),
            ..Default::default()
        },
        ..created(&["work"])
    }
}

/// At least one entry of each kind.
fn later() -> Vec<Event> {
    let prompt = |number: u32| id::<PromptId>(100 + number);
    let tool = |status: &str| {
        let update =
            json!({ "sessionUpdate": "tool_call_update", "toolCallId": "push", "status": status });
        tool_call(&update)
    };
    let title = json!({ "sessionUpdate": "session_info_update", "title": "Login page" });
    let question = json!("mycelium-runtime/1");
    let limits = LimitChoices {
        containers: Some(true),
        ..Default::default()
    };
    let tags = tag_set(&["home", "work"]);
    let (server, tool_name) = (id::<McpServerId>(3), "read".to_owned());

    vec![
        TagsChanged { tags }.into(),
        LimitsChanged { limits }.into(),
        RouteChanged {
            route: Some(id::<RouteId>(5)),
            agent: None,
        }
        .into(),
        ArchiveChanged { archived: true }.into(),
        ToolAllowed {
            server,
            tool: tool_name,
        }
        .into(),
        queued(prompt(1)).into(),
        queued(prompt(2)).into(),
        paused(),
        starting(),
        ready(),
        accepted(prompt(1)),
        tool_call(&title),
        tool("in_progress"),
        tool("completed"),
        permission_request(&json!(1)),
        elicitation(&json!(2)),
        permission_question(&question),
        from_client(&json!({ "jsonrpc": "2.0", "id": 2, "result": {} })),
        from_runtime(&json!({
            "jsonrpc": "2.0",
            "method": "$/cancel_request",
            "params": { "requestId": question },
        })),
        StopRequested {}.into(),
        paused(),
        ended(TurnOutcome::OutOfUsage { resets_at: None }),
        PromptWithdrawn {
            prompt: prompt(2),
            by: WithdrawnBy::Person,
        }
        .into(),
        queued(prompt(3)).into(),
        accepted(prompt(3)),
        tool("in_progress"),
        elicitation(&json!(3)),
        ended(TurnOutcome::Finished),
        queued(prompt(4)).into(),
        accepted(prompt(4)),
        tool("in_progress"),
        exited(ExitCause::Crashed),
        permission_question(&json!("mycelium-runtime/2")),
        ChatLeaving {
            to: MachineId::new("orion"),
            reason: MoveReason::Requested,
            uncounted_tokens: None,
        }
        .into(),
        moved("/srv/atlas"),
        starting(),
        ended(TurnOutcome::Stopped),
        exited(ExitCause::SessionLost),
        SummaryWritten {
            text: "Tests pass.".to_owned(),
            reason: Some(MoveReason::Compaction),
        }
        .into(),
        ImagesLeftOut { count: 2 }.into(),
        ChatNotShortened {
            detail: "The agent was stopped".to_owned(),
        }
        .into(),
        GitOutOfReach {
            detail: "Git does not work in this chat".to_owned(),
        }
        .into(),
        PlaceChanged {
            place: PlaceChoice {
                machine: Some(MachineId::new("orion")),
                policy: Some(GroupPolicy::Isolated),
            },
        }
        .into(),
        RepositoryChosen {
            repository: Repository {
                tool: id::<GitToolId>(6),
                address: "https://git.example.com/studio/harbour.git".to_owned(),
            },
        }
        .into(),
        RepositoryCloned {}.into(),
        AppNoted {
            app: AppId::new("memories"),
            text: "Used 2 memories about harbour".to_owned(),
        }
        .into(),
        InputsGiven {
            app: AppId::new("memories"),
            inputs: AgentInputs {
                instructions: Some(Address {
                    scope: Scope::Group(Some(id::<GroupId>(1))),
                    key: "instructions/work".to_owned(),
                }),
                environment: None,
            },
        }
        .into(),
        NotEnforced {
            detail: "This machine cannot limit memory".to_owned(),
        }
        .into(),
        starting(),
        ready(),
        TurnStarted {}.into(),
        tool("in_progress"),
        exited(ExitCause::Stopped),
    ]
}

/// A new kind of entry does not compile here until it is listed. Add one to
/// [`later`] too.
fn is_listed(event: &Event) -> bool {
    match event {
        Event::ChatCreated(_)
        | Event::TagsChanged(_)
        | Event::ArchiveChanged(_)
        | Event::RouteChanged(_)
        | Event::PlaceChanged(_)
        | Event::RepositoryChosen(_)
        | Event::RepositoryCloned(_)
        | Event::LimitsChanged(_)
        | Event::ToolAllowed(_)
        | Event::AppNoted(_)
        | Event::InputsGiven(_)
        | Event::PromptQueued(_)
        | Event::PromptWithdrawn(_)
        | Event::PromptAccepted(_)
        | Event::TurnStarted(_)
        | Event::ChatPaused(_)
        | Event::ChatLeaving(_)
        | Event::SummaryWritten(_)
        | Event::ChatNotShortened(_)
        | Event::ImagesLeftOut(_)
        | Event::GitOutOfReach(_)
        | Event::NotEnforced(_)
        | Event::ChatMoved(_)
        | Event::AgentStarting(_)
        | Event::SessionReady(_)
        | Event::AcpMessage(_)
        | Event::StopRequested(_)
        | Event::TurnEnded(_)
        | Event::AgentExited(_) => true,
    }
}

#[test]
fn entries_mean_something_else_only_in_a_new_state_version() {
    let test = TestLog::new();
    let chat = id::<ChatId>(4);
    let kept = || {
        let row = "SELECT state_version, state FROM chats";
        let read = |row: &rusqlite::Row| Ok((row.get(0)?, row.get(1)?));
        let kept: (i64, String) = test.database().query_row(row, [], read).unwrap();
        kept
    };

    test.log
        .create_chat(chat, Term::FIRST, NOW, &first())
        .unwrap();
    let (version, mut states) = kept();
    states.push('\n');
    for event in later() {
        assert!(is_listed(&event));
        test.append(chat, &[event]);
        states.push_str(&kept().1);
        states.push('\n');
    }

    let file = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/kept_states")
        .join(format!("{version}.jsonl"));
    let found = Path::new(env!("CARGO_TARGET_TMPDIR")).join("kept_states.jsonl");
    fs::write(&found, &states).unwrap();
    let expected = fs::read_to_string(&file).unwrap_or_default();
    assert!(
        states == expected,
        "The same entries give another state than {} says. Raise STATE_VERSION, \
         delete that file and save {} under the new version. Keep the version \
         only if no build has written it yet.",
        file.display(),
        found.display(),
    );
}
