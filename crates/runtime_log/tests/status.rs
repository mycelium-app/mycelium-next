mod support;

use std::collections::BTreeSet;

use runtime_log::Error;
use runtime_protocol::{
    git::Repository,
    id::{
        AppId, ChatId, GitToolId, MachineId, McpServerId, Position, PromptId, RouteId, Term,
        Timestamp,
    },
    log::{
        AppNoted, ArchiveChanged, ChatCreated, ChatFolder, Event, ExitCause, LimitsChanged,
        PlaceChanged, PromptQueued, PromptWithdrawn, RepositoryChosen, Status, ToolAllowed,
        TurnOutcome, TurnStarted, WithdrawnBy,
    },
    settings::{GroupPolicy, LimitChoices, PlaceChoice},
};
use serde_json::json;
use support::*;

fn status_after(test: &TestLog, chat: ChatId, events: &[Event]) -> Status {
    test.append(chat, events);
    test.state(chat).status()
}

fn chat_in_a_turn(test: &TestLog) -> (ChatId, PromptId) {
    let chat = test.new_chat();
    let prompt = PromptId::generate();
    test.append(
        chat,
        &[queued(prompt).into(), starting(), ready(), accepted(prompt)],
    );
    (chat, prompt)
}

fn unfinished_tool_calls(test: &TestLog, chat: ChatId) -> Vec<String> {
    let turn = test.state(chat).turn.expect("an open turn");
    turn.unfinished_tool_calls
        .into_iter()
        .map(|open| open.tool_call)
        .collect()
}

#[test]
fn a_chat_goes_from_idle_through_a_turn_and_back() {
    let test = TestLog::new();
    let chat = test.new_chat();
    let prompt = PromptId::generate();

    assert_eq!(test.state(chat).status(), Status::Idle);
    assert_eq!(
        status_after(&test, chat, &[queued(prompt).into()]),
        Status::Idle
    );
    assert_eq!(status_after(&test, chat, &[starting()]), Status::Starting);
    assert_eq!(status_after(&test, chat, &[ready()]), Status::Idle);
    assert_eq!(
        status_after(&test, chat, &[accepted(prompt)]),
        Status::Working
    );
    assert_eq!(
        status_after(&test, chat, &[text_chunk("Hi")]),
        Status::Working
    );
    assert_eq!(
        status_after(&test, chat, &[ended(TurnOutcome::Finished)]),
        Status::Idle
    );
    assert_eq!(
        status_after(&test, chat, &[exited(ExitCause::Stopped)]),
        Status::Idle
    );
}

#[test]
fn a_turn_that_could_not_finish_leaves_the_chat_failed_until_it_runs_again() {
    let failures = [
        TurnOutcome::Failed {
            message: "overloaded".to_owned(),
        },
        TurnOutcome::OutOfUsage { resets_at: None },
    ];
    for outcome in failures {
        let test = TestLog::new();
        let (chat, _) = chat_in_a_turn(&test);
        let next = PromptId::generate();

        assert_eq!(status_after(&test, chat, &[ended(outcome)]), Status::Failed);
        assert_eq!(
            status_after(&test, chat, &[queued(next).into(), accepted(next)]),
            Status::Working
        );
    }
}

#[test]
fn a_chat_works_while_its_agent_is_in_a_turn_of_its_own() {
    let test = TestLog::new();
    let (chat, _) = chat_in_a_turn(&test);
    test.append(chat, &[ended(TurnOutcome::Finished)]);

    assert_eq!(
        status_after(&test, chat, &[TurnStarted {}.into()]),
        Status::Working
    );
    let state = test.state(chat);
    assert_eq!(state.turn.unwrap().started, Some(state.newest));
    assert_eq!(
        status_after(&test, chat, &[ended(TurnOutcome::Finished)]),
        Status::Idle
    );
}

#[test]
fn a_message_joins_a_turn_that_the_agent_started_by_itself() {
    let test = TestLog::new();
    let (chat, _) = chat_in_a_turn(&test);
    let prompt = PromptId::generate();
    test.append(chat, &[ended(TurnOutcome::Finished), TurnStarted {}.into()]);
    let started = test.state(chat).newest;
    test.append(chat, &[queued(prompt).into(), accepted(prompt)]);

    let turn = test.state(chat).turn.unwrap();
    assert_eq!((turn.started, turn.prompts), (Some(started), vec![prompt]));
}

#[test]
fn nothing_goes_on_after_the_agent_of_a_turn_of_its_own_is_gone() {
    let test = TestLog::new();
    for (cause, status) in [
        (ExitCause::Stopped, Status::Idle),
        (ExitCause::Crashed, Status::Failed),
    ] {
        let (chat, _) = chat_in_a_turn(&test);
        test.append(chat, &[ended(TurnOutcome::Finished), TurnStarted {}.into()]);

        assert_eq!(status_after(&test, chat, &[exited(cause)]), status);
        let state = test.state(chat);
        assert_eq!((state.turn, state.interrupted), (None, None));
    }
}

#[test]
fn an_agent_that_goes_away_fails_the_chat_only_if_it_was_needed() {
    let test = TestLog::new();
    let (busy, _) = chat_in_a_turn(&test);
    let (stopped, _) = chat_in_a_turn(&test);
    let (idle, _) = chat_in_a_turn(&test);
    let never_ready = test.new_chat();
    test.append(idle, &[ended(TurnOutcome::Finished)]);
    test.append(never_ready, &[starting()]);

    assert_eq!(
        status_after(&test, busy, &[exited(ExitCause::Crashed)]),
        Status::Failed
    );
    assert_eq!(
        status_after(&test, stopped, &[exited(ExitCause::Stopped)]),
        Status::Idle
    );
    assert_eq!(
        status_after(&test, idle, &[exited(ExitCause::Crashed)]),
        Status::Idle
    );
    assert_eq!(
        status_after(&test, never_ready, &[exited(ExitCause::Crashed)]),
        Status::Failed
    );
    assert_eq!(status_after(&test, busy, &[starting()]), Status::Starting);
}

#[test]
fn a_chat_waits_until_the_agent_and_runtime_have_every_answer() {
    let test = TestLog::new();
    let (chat, _) = chat_in_a_turn(&test);

    let entries = test.append(
        chat,
        &[elicitation(&json!(7)), permission_question(&json!("7"))],
    );

    let state = test.state(chat);
    assert_eq!(state.status(), Status::Waiting);
    let open: Vec<Position> = state
        .open_requests
        .iter()
        .map(|request| request.position)
        .collect();
    assert_eq!(open, [entries[0].position, entries[1].position]);
    let answer_number = from_client(&json!({ "jsonrpc": "2.0", "id": 7, "result": {} }));
    let answer_text = from_client(
        &json!({ "jsonrpc": "2.0", "id": "7", "error": { "code": -32800, "message": "" } }),
    );
    assert_eq!(status_after(&test, chat, &[answer_number]), Status::Waiting);
    assert_eq!(status_after(&test, chat, &[answer_text]), Status::Working);
}

#[test]
fn a_request_no_longer_waits_when_the_agent_takes_it_back_or_goes_away() {
    let test = TestLog::new();
    let (cancelled, _) = chat_in_a_turn(&test);
    let (gone, _) = chat_in_a_turn(&test);
    let cancel = from_agent(
        &json!({ "jsonrpc": "2.0", "method": "$/cancel_request", "params": { "requestId": 1 } }),
    );
    let ask = elicitation(&json!(1));

    assert_eq!(
        status_after(&test, cancelled, &[ask.clone(), cancel]),
        Status::Working
    );
    assert_eq!(
        status_after(&test, gone, &[ask, exited(ExitCause::Stopped)]),
        Status::Idle
    );
    assert!(test.state(gone).open_requests.is_empty());
}

#[test]
fn a_question_no_longer_waits_when_runtime_takes_it_back() {
    let test = TestLog::new();
    let (chat, _) = chat_in_a_turn(&test);
    let question = json!("mycelium-runtime/1");
    let cancel = from_runtime(&json!({
        "jsonrpc": "2.0",
        "method": "$/cancel_request",
        "params": { "requestId": question },
    }));
    test.append(
        chat,
        &[elicitation(&json!(1)), permission_question(&question)],
    );

    test.append(chat, &[cancel]);

    let open = test.state(chat).open_requests;
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].request, json!(1));
}

#[test]
fn a_permission_request_of_the_agent_is_not_a_question_for_a_person() {
    let test = TestLog::new();
    let (chat, _) = chat_in_a_turn(&test);
    let answer = from_runtime(&json!({ "jsonrpc": "2.0", "id": 1, "result": {} }));

    assert_eq!(
        status_after(&test, chat, &[permission_request(&json!(1))]),
        Status::Working
    );
    assert_eq!(status_after(&test, chat, &[answer]), Status::Working);
}

#[test]
fn a_paused_chat_says_why_until_an_agent_starts() {
    let test = TestLog::new();
    let chat = test.new_chat();
    let [first, second] = [(); 2].map(|()| PromptId::generate());
    test.append(chat, &[queued(first).into(), queued(second).into()]);

    assert_eq!(status_after(&test, chat, &[paused()]), Status::Paused);
    let test = test.reopen();
    let reason = test.state(chat).paused.unwrap();
    assert_eq!(reason.until, Some(Timestamp(9_000)));
    assert_eq!(reason.detail, "No usage is left until 12:00 UTC.");

    assert_eq!(status_after(&test, chat, &[starting()]), Status::Starting);
    assert_eq!(status_after(&test, chat, &[ready()]), Status::Idle);
    assert_eq!(test.state(chat).paused, None);
}

#[test]
fn a_chat_is_no_longer_paused_when_no_prompt_waits() {
    let test = TestLog::new();
    let (chat, interrupted) = chat_in_a_turn(&test);
    let [first, second] = [(); 2].map(|()| PromptId::generate());
    let withdrawn = |prompt| {
        let by = WithdrawnBy::Person;
        PromptWithdrawn { prompt, by }.into()
    };
    test.append(
        chat,
        &[
            exited(ExitCause::Interrupted),
            queued(first).into(),
            queued(second).into(),
            paused(),
        ],
    );

    for prompt in [first, second] {
        assert_eq!(
            status_after(&test, chat, &[withdrawn(prompt)]),
            Status::Paused
        );
    }

    assert_eq!(
        status_after(&test, chat, &[withdrawn(interrupted)]),
        Status::Idle
    );
}

#[test]
fn giving_up_the_interrupted_turn_ends_the_pause_if_nothing_else_waits() {
    let test = TestLog::new();
    let (chat, _) = chat_in_a_turn(&test);
    test.append(chat, &[exited(ExitCause::Interrupted), paused()]);

    let status = status_after(&test, chat, &[ended(TurnOutcome::Stopped)]);

    assert_eq!(status, Status::Idle);
}

#[test]
fn a_pause_during_a_turn_outlasts_it_only_if_a_prompt_waits() {
    let test = TestLog::new();
    let (nothing_waits, _) = chat_in_a_turn(&test);
    let (one_waits, _) = chat_in_a_turn(&test);
    let (interrupted, _) = chat_in_a_turn(&test);
    test.append(one_waits, &[queued(PromptId::generate()).into()]);
    let finished = ended(TurnOutcome::Finished);

    assert_eq!(
        status_after(&test, nothing_waits, &[paused(), finished.clone()]),
        Status::Idle
    );
    assert_eq!(
        status_after(&test, one_waits, &[paused(), finished]),
        Status::Paused
    );
    assert_eq!(
        status_after(
            &test,
            interrupted,
            &[paused(), exited(ExitCause::Interrupted)]
        ),
        Status::Paused
    );
}

#[test]
fn a_question_of_an_agent_that_has_gone_does_not_wait() {
    let test = TestLog::new();
    let (chat, _) = chat_in_a_turn(&test);
    let question = elicitation(&json!(1));

    let status = status_after(&test, chat, &[exited(ExitCause::Stopped), question]);

    assert_eq!(status, Status::Idle);
}

#[test]
fn runtime_can_ask_in_a_chat_without_an_agent() {
    let test = TestLog::new();
    let id = json!("mycelium-runtime/1");
    let answer = from_client(&json!({ "jsonrpc": "2.0", "id": id, "result": {} }));
    let withdrawal = from_runtime(&json!({
        "jsonrpc": "2.0",
        "method": "$/cancel_request",
        "params": { "requestId": id },
    }));

    for end in [answer, withdrawal] {
        let chat = test.new_chat();
        test.append(chat, &[ArchiveChanged { archived: true }.into()]);

        let asked = status_after(&test, chat, &[permission_question(&id)]);
        assert_eq!(asked, Status::Waiting);
        assert!(!test.state(chat).archived);

        assert_eq!(status_after(&test, chat, &[end]), Status::Idle);
    }
}

#[test]
fn a_question_that_runtime_asks_again_is_open_where_it_was_asked_last() {
    let test = TestLog::new();
    let chat = test.new_chat();
    let id = json!("mycelium-runtime/1");
    test.append(chat, &[permission_question(&id)]);

    for change in [starting(), exited(ExitCause::Stopped)] {
        test.append(chat, &[change]);
        assert_eq!(test.state(chat).open_requests, []);

        let again = test.append(chat, &[permission_question(&id)]);
        let open = test.state(chat).open_requests;
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].request, id);
        assert_eq!(open[0].position, again[0].position);
    }
}

#[test]
fn an_agent_that_accepts_a_prompt_ends_the_pause() {
    let test = TestLog::new();
    let chat = test.new_chat();
    let [first, second] = [(); 2].map(|()| PromptId::generate());
    test.append(
        chat,
        &[
            starting(),
            ready(),
            queued(first).into(),
            queued(second).into(),
            paused(),
        ],
    );

    test.append(chat, &[accepted(first), ended(TurnOutcome::Finished)]);

    assert_eq!(test.state(chat).status(), Status::Idle);
}

#[test]
fn a_chosen_folder_follows_the_chat_to_another_machine() {
    let test = TestLog::new();
    let chosen = ChatId::generate();
    let choice = ChatCreated {
        folder: ChatFolder::Chosen("/work/atlas".to_owned()),
        ..created(&[])
    };
    let made = test.log.create_chat(chosen, Term::FIRST, NOW, &choice);
    made.unwrap();
    let throwaway = test.new_chat();

    for chat in [chosen, throwaway] {
        test.append(chat, &[moved("/srv/atlas")]);
    }

    let folder = ChatFolder::Chosen("/srv/atlas".to_owned());
    assert_eq!(test.state(chosen).folder, folder);
    assert_eq!(test.state(throwaway).folder, ChatFolder::Throwaway);
}

#[test]
fn the_path_of_a_chat_is_where_it_moved_to_or_its_agent_started() {
    let test = TestLog::new();
    let chat = test.new_chat();
    let path_after = |event: Event| {
        test.append(chat, &[event]);
        test.state(chat).path.unwrap()
    };
    assert_eq!(test.state(chat).path, None);

    assert_eq!(path_after(starting()), "/work/atlas");
    assert_eq!(path_after(moved("/srv/atlas")), "/srv/atlas");
    assert_eq!(path_after(starting()), "/work/atlas");
}

#[test]
fn a_chat_that_moved_left_its_agent_behind_but_keeps_its_session() {
    let test = TestLog::new();
    let (chat, prompt) = chat_in_a_turn(&test);

    test.append(chat, &[elicitation(&json!(1)), moved("/srv/atlas")]);

    let state = test.state(chat);
    assert!(!state.has_agent());
    assert_eq!(state.status(), Status::Idle);
    assert_eq!(state.interrupted.unwrap().prompts, [prompt]);
    assert!(state.session.is_some());
}

#[test]
fn a_chat_keeps_its_route_and_its_newest_limits() {
    let test = TestLog::new();
    let chat = ChatId::generate();
    let route = Some(RouteId::generate());
    let limits = LimitChoices {
        web_search: Some(false),
        memory_megabytes: Some(None),
        ..Default::default()
    };
    let choice = ChatCreated {
        route,
        limits: limits.clone(),
        ..created(&[])
    };
    test.log
        .create_chat(chat, Term::FIRST, NOW, &choice)
        .unwrap();

    let test = test.reopen();
    assert_eq!(test.state(chat).route, route);
    assert_eq!(test.state(chat).limits, limits);

    let limits = LimitChoices {
        containers: Some(true),
        ..Default::default()
    };
    let changed = LimitsChanged {
        limits: limits.clone(),
    };
    test.append(chat, &[changed.into()]);
    assert_eq!(test.state(chat).limits, limits);
}

#[test]
fn a_chat_keeps_the_newest_place_a_person_chose() {
    let test = TestLog::new();
    let chat = test.new_chat();
    assert_eq!(test.state(chat).place, PlaceChoice::default());
    let both = PlaceChoice {
        machine: Some(MachineId::new("orion")),
        policy: Some(GroupPolicy::None),
    };
    let only_policy = PlaceChoice {
        machine: None,
        policy: Some(GroupPolicy::Isolated),
    };

    test.append(
        chat,
        &[PlaceChanged {
            place: both.clone(),
        }
        .into()],
    );
    let test = test.reopen();
    assert_eq!(test.state(chat).place, both);

    let place = only_policy.clone();
    test.append(chat, &[PlaceChanged { place }.into()]);
    let test = test.reopen();
    assert_eq!(test.state(chat).place, only_policy);
}

#[test]
fn a_line_from_an_app_leaves_the_chat_as_it_was() {
    let test = TestLog::new();
    let chat = test.new_chat();
    test.append(chat, &[ArchiveChanged { archived: true }.into()]);
    let before = test.state(chat);
    let note = AppNoted {
        app: AppId::new("memories"),
        text: "Used 2 memories about harbour".to_owned(),
    };

    test.append(chat, &[note.into()]);

    let mut after = test.state(chat);
    assert_eq!(after.status(), Status::Idle);
    assert_ne!(after.newest, before.newest);
    after.newest = before.newest;
    assert_eq!(after, before);
}

#[test]
fn a_chat_remembers_each_tool_a_person_allowed() {
    let test = TestLog::new();
    let chat = test.new_chat();
    let [files, mail] = [(); 2].map(|()| McpServerId::generate());
    let allow = |server, tool: &str| {
        let tool = tool.to_owned();
        ToolAllowed { server, tool }.into()
    };

    test.append(
        chat,
        &[
            allow(files, "read"),
            allow(mail, "read"),
            allow(files, "read"),
        ],
    );

    let test = test.reopen();
    let allowed = [files, mail].map(|server| (server, "read".to_owned()));
    assert_eq!(test.state(chat).allowed_tools, BTreeSet::from(allowed));
}

#[test]
fn messages_that_only_look_like_requests_do_not_make_a_chat_wait() {
    let test = TestLog::new();
    let (chat, _) = chat_in_a_turn(&test);
    let own_request = from_client(&json!({ "id": 1, "method": "session/prompt", "params": {} }));
    let answer_to_it = from_agent(&json!({ "id": 1, "result": {} }));
    let notification = from_agent(&json!({ "method": "session/update", "params": {} }));
    let not_a_message = from_agent(&json!(["id", "method"]));

    let status = status_after(
        &test,
        chat,
        &[own_request, answer_to_it, notification, not_a_message],
    );

    assert_eq!(status, Status::Working);
}

#[test]
fn a_crash_during_a_turn_shows_which_prompt_and_tool_call_have_no_end() {
    let test = TestLog::new();
    let (chat, prompt) = chat_in_a_turn(&test);
    let call = |id: &str, status: &str| {
        tool_call(
            &json!({ "sessionUpdate": "tool_call_update", "toolCallId": id, "status": status }),
        )
    };
    test.append(
        chat,
        &[
            call("read", "in_progress"),
            call("read", "completed"),
            call("push", "pending"),
            call("push", "in_progress"),
        ],
    );

    let test = test.reopen();
    assert_eq!(test.state(chat).turn.unwrap().prompts, [prompt]);

    test.append(chat, &[exited(ExitCause::Crashed)]);
    let state = test.state(chat);
    let interrupted = state.interrupted.unwrap();
    assert_eq!(state.turn, None);
    assert_eq!(interrupted.prompts, [prompt]);
    assert_eq!(interrupted.unfinished_tool_calls.len(), 1);
    assert_eq!(interrupted.unfinished_tool_calls[0].tool_call, "push");

    test.append(chat, &[starting(), ready()]);
    let state = test.state(chat);
    assert_eq!(state.status(), Status::Idle);
    assert_eq!(state.interrupted, Some(interrupted));

    test.append(chat, &[accepted(prompt)]);
    let state = test.state(chat);
    assert_eq!(state.status(), Status::Working);
    assert_eq!(state.interrupted, None);
}

#[test]
fn every_prompt_of_an_interrupted_turn_can_be_accepted_again() {
    let test = TestLog::new();
    let (chat, first) = chat_in_a_turn(&test);
    let [second, fresh] = [(); 2].map(|()| PromptId::generate());
    test.append(
        chat,
        &[
            queued(second).into(),
            accepted(second),
            exited(ExitCause::Crashed),
            starting(),
            ready(),
            queued(fresh).into(),
            accepted(fresh),
            ended(TurnOutcome::Finished),
        ],
    );

    let test = test.reopen();
    let still_open = test.state(chat).interrupted.unwrap();
    assert_eq!(still_open.prompts, [first, second]);

    test.append(chat, &[accepted(first)]);
    assert_eq!(test.state(chat).interrupted.unwrap().prompts, [second]);
    test.append(chat, &[accepted(second)]);
    assert_eq!(test.state(chat).interrupted, None);
}

#[test]
fn an_interrupted_prompt_can_be_withdrawn_when_it_cannot_continue() {
    let test = TestLog::new();
    let (chat, prompt) = chat_in_a_turn(&test);
    test.append(chat, &[exited(ExitCause::Crashed), starting(), ready()]);

    test.append(
        chat,
        &[PromptWithdrawn {
            prompt,
            by: WithdrawnBy::Person,
        }
        .into()],
    );

    assert_eq!(test.state(chat).interrupted, None);
    let again = test
        .log
        .append(chat, Term::FIRST, NOW, &[accepted(prompt)], None);
    assert!(matches!(again, Err(Error::PromptNotQueued(_))));
}

#[test]
fn ending_the_turn_while_none_runs_gives_up_what_was_interrupted() {
    let test = TestLog::new();
    let (chat, prompt) = chat_in_a_turn(&test);

    test.append(
        chat,
        &[exited(ExitCause::Crashed), ended(TurnOutcome::Stopped)],
    );

    assert_eq!(test.state(chat).interrupted, None);
    let again = test
        .log
        .append(chat, Term::FIRST, NOW, &[accepted(prompt)], None);
    assert!(matches!(again, Err(Error::PromptNotQueued(_))));
}

#[test]
fn a_new_agent_shows_that_the_last_turn_was_cut_off_without_a_recorded_exit() {
    let test = TestLog::new();
    let (chat, _) = chat_in_a_turn(&test);

    test.append(chat, &[elicitation(&json!(1)), starting()]);

    let state = test.state(chat);
    assert_eq!(state.status(), Status::Starting);
    assert!(state.interrupted.is_some());
}

#[test]
fn a_tool_call_without_a_status_is_unfinished_when_announced_and_unchanged_later() {
    let test = TestLog::new();
    let (chat, _) = chat_in_a_turn(&test);
    let update = |update| test.append(chat, &[tool_call(&update)]);

    update(json!({ "sessionUpdate": "tool_call", "toolCallId": "a", "title": "Run" }));
    update(json!({ "sessionUpdate": "tool_call_update", "toolCallId": "b", "title": "Read" }));
    assert_eq!(unfinished_tool_calls(&test, chat), ["a", "b"]);

    update(json!({ "sessionUpdate": "tool_call_update", "toolCallId": "a", "status": "failed" }));
    update(
        json!({ "sessionUpdate": "tool_call_update", "toolCallId": "b", "status": "cancelled" }),
    );
    update(json!({ "sessionUpdate": "tool_call_update", "toolCallId": "a", "title": "Ran" }));
    assert!(unfinished_tool_calls(&test, chat).is_empty());
}

#[test]
fn a_prompt_sent_during_a_turn_joins_it() {
    let test = TestLog::new();
    let (chat, first) = chat_in_a_turn(&test);
    let second = PromptId::generate();

    test.append(chat, &[queued(second).into(), accepted(second)]);

    assert_eq!(test.state(chat).turn.unwrap().prompts, [first, second]);
}

#[test]
fn an_agent_exists_from_its_start_until_its_exit() {
    let test = TestLog::new();
    let chat = test.new_chat();
    let has_agent_after = |event| {
        test.append(chat, &[event]);
        test.state(chat).has_agent()
    };

    assert!(!test.state(chat).has_agent());
    assert!(has_agent_after(starting()));
    assert!(has_agent_after(ready()));
    assert!(!has_agent_after(exited(ExitCause::Crashed)));
}

#[test]
fn the_session_to_resume_outlives_its_agent() {
    let test = TestLog::new();
    let (chat, _) = chat_in_a_turn(&test);

    test.append(
        chat,
        &[ended(TurnOutcome::Finished), exited(ExitCause::Stopped)],
    );

    let session = test.state(chat).session.unwrap();
    assert_eq!(session.session.as_str(), "session-1");
    assert_eq!(session.harness.as_str(), "claude");
}

#[test]
fn a_session_needs_an_agent_that_is_still_there() {
    let test = TestLog::new();
    let chat = test.new_chat();
    let start_session = || test.log.append(chat, Term::FIRST, NOW, &[ready()], None);

    assert!(matches!(start_session(), Err(Error::NoAgentStarted)));
    test.append(chat, &[starting(), exited(ExitCause::Stopped)]);
    assert!(matches!(start_session(), Err(Error::NoAgentStarted)));
}

#[test]
fn only_an_exit_that_a_person_must_deal_with_fails_the_chat() {
    let causes = [
        (ExitCause::Crashed, Status::Failed),
        (ExitCause::ModelNotOffered, Status::Failed),
        (ExitCause::SignedOut, Status::Failed),
        (ExitCause::NotInstalled, Status::Failed),
        (ExitCause::Interrupted, Status::Idle),
        (ExitCause::SessionLost, Status::Idle),
        (ExitCause::Stopped, Status::Idle),
    ];
    let test = TestLog::new();
    for (cause, status) in causes {
        let (chat, _) = chat_in_a_turn(&test);
        assert_eq!(status_after(&test, chat, &[exited(cause)]), status);
        let has_session = test.state(chat).session.is_some();
        assert_eq!(has_session, cause != ExitCause::SessionLost);
    }
}

#[test]
fn the_title_is_the_start_of_the_first_prompt_until_the_agent_gives_one() {
    let test = TestLog::new();
    let chat = test.new_chat();
    let title = || test.state(chat).title().map(str::to_owned);
    let send = |content: serde_json::Value| {
        let prompt = PromptId::generate();
        let content = raw(&content);
        test.append(chat, &[PromptQueued { prompt, content }.into()]);
    };
    let info = |update| test.append(chat, &[tool_call(&update)]);

    assert_eq!(title(), None);
    send(json!([{ "type": "image", "data": "" }]));
    assert_eq!(title(), None);
    let long = format!("Fix  the\nlogin {}", "page ".repeat(40));
    send(json!([{ "type": "image", "data": "" }, { "type": "text", "text": long }]));
    let from_prompt = title().unwrap();
    assert!(from_prompt.starts_with("Fix the login page page"));
    assert!((70..=80).contains(&from_prompt.chars().count()));
    send(json!([{ "type": "text", "text": "Something else" }]));
    assert_eq!(title(), Some(from_prompt.clone()));

    info(json!({ "sessionUpdate": "session_info_update", "title": "Login page" }));
    info(json!({ "sessionUpdate": "session_info_update", "updatedAt": "2026-01-01T00:00:00Z" }));
    assert_eq!(title().as_deref(), Some("Login page"));
    info(json!({ "sessionUpdate": "session_info_update", "title": null }));
    assert_eq!(title(), Some(from_prompt));
}

#[test]
fn an_archived_chat_comes_back_with_a_prompt_or_a_question_of_its_agent() {
    let test = TestLog::new();
    let (chat, _) = chat_in_a_turn(&test);
    let archive = || Event::from(ArchiveChanged { archived: true });
    let is_archived_after = |event: Event| {
        test.append(chat, &[event]);
        test.state(chat).archived
    };

    assert!(is_archived_after(archive()));
    assert_eq!(test.state(chat).status(), Status::Working);
    assert!(is_archived_after(text_chunk("Still at it")));
    assert!(!is_archived_after(elicitation(&json!(1))));

    assert!(is_archived_after(archive()));
    assert!(is_archived_after(ended(TurnOutcome::Finished)));
    assert!(!is_archived_after(queued(PromptId::generate()).into()));

    assert!(is_archived_after(archive()));
    assert!(!is_archived_after(
        ArchiveChanged { archived: false }.into()
    ));
}

#[test]
fn a_chat_moves_up_with_a_prompt_or_the_end_of_a_turn_and_not_while_its_agent_writes() {
    let test = TestLog::new();
    let (other, _) = chat_in_a_turn(&test);
    let (chat, _) = chat_in_a_turn(&test);
    let first_after = |chat: ChatId, at: u64, event: Event| {
        let at = Timestamp(at);
        let appended = test.log.append(chat, Term::FIRST, at, &[event], None);
        appended.unwrap();
        test.log.chats(&BTreeSet::new()).unwrap()[0].0
    };

    let prompt = queued(PromptId::generate()).into();
    assert_eq!(first_after(chat, 2_000, prompt), chat);
    assert_eq!(first_after(other, 3_000, text_chunk("Hi")), chat);
    let end = ended(TurnOutcome::Finished);
    assert_eq!(first_after(other, 4_000, end), other);
}

#[test]
fn a_chat_is_no_longer_paused_once_its_repository_is_cloned_again() {
    let test = TestLog::new();
    let chat = test.new_chat();
    let harbour = Event::from(RepositoryChosen {
        repository: Repository {
            tool: GitToolId::generate(),
            address: "https://git.example.com/studio/harbour".to_owned(),
        },
    });
    assert_eq!(status_after(&test, chat, &[paused()]), Status::Paused);
    assert_eq!(status_after(&test, chat, &[harbour]), Status::Idle);
}
