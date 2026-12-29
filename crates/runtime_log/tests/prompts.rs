mod support;

use runtime_log::{Error, Queued, Withdrawn};
use runtime_protocol::{
    id::{ChatId, PromptId, Term},
    log::{Event, ExitCause, PromptQueued, TurnOutcome},
    raw::RawJson,
};
use support::*;

fn queue(test: &TestLog, chat: ChatId, prompt: PromptId) -> Result<Queued, Error> {
    test.log
        .queue_prompt(chat, Term::FIRST, NOW, &queued(prompt))
}

fn withdraw(test: &TestLog, chat: ChatId, prompt: PromptId) -> Result<Withdrawn, Error> {
    test.log.withdraw_prompt(chat, Term::FIRST, NOW, prompt)
}

fn queue_of(test: &TestLog, chat: ChatId) -> Vec<PromptId> {
    let state = test.state(chat);
    state.queue.iter().map(|queued| queued.prompt).collect()
}

#[test]
fn prompts_leave_the_queue_when_accepted_or_withdrawn() {
    let test = TestLog::new();
    let chat = test.new_chat();
    let [first, second, third] = [(); 3].map(|()| PromptId::generate());
    for prompt in [first, second, third] {
        assert!(matches!(queue(&test, chat, prompt), Ok(Queued::New(_))));
    }

    assert_eq!(queue_of(&test, chat), [first, second, third]);

    test.append(chat, &[accepted(first)]);
    let withdrawn = withdraw(&test, chat, third).unwrap();

    assert!(matches!(withdrawn, Withdrawn::New(_)));
    assert_eq!(queue_of(&test, chat), [second]);
    let position = test.state(chat).queue[0].position;
    let entry = test.log.entry(chat, position).unwrap().unwrap();
    assert_eq!(
        entry.read().unwrap(),
        Some(Event::PromptQueued(queued(second)))
    );
}

#[test]
fn a_prompt_is_queued_once_however_often_it_is_sent() {
    let test = TestLog::new();
    let chat = test.new_chat();
    let ran = PromptId::generate();
    let taken_back = PromptId::generate();
    queue(&test, chat, ran).unwrap();
    assert_eq!(queue(&test, chat, ran).unwrap(), Queued::AlreadyThere);
    queue(&test, chat, taken_back).unwrap();
    withdraw(&test, chat, taken_back).unwrap();
    test.append(chat, &[accepted(ran), ended(TurnOutcome::Finished)]);
    let before = test.read_all(chat);

    let test = test.reopen();
    for prompt in [ran, taken_back] {
        assert_eq!(queue(&test, chat, prompt).unwrap(), Queued::AlreadyThere);
    }

    assert_eq!(test.read_all(chat), before);
    assert!(matches!(
        test.log
            .append(chat, Term::FIRST, NOW, &[queued(ran).into()], None),
        Err(Error::PromptAlreadyQueued(_))
    ));
}

#[test]
fn a_prompt_id_cannot_be_used_for_other_content() {
    let test = TestLog::new();
    let chat = test.new_chat();
    let prompt = PromptId::generate();
    queue(&test, chat, prompt).unwrap();
    let send = |content: &str| {
        let content = RawJson::parse(content.to_owned()).unwrap();
        test.log
            .queue_prompt(chat, Term::FIRST, NOW, &PromptQueued { prompt, content })
    };

    let same_with_spaces = send(r#"[ {"text": "Hello", "type": "text"} ]"#);
    let different = send(r#"[{"type":"text","text":"Goodbye"}]"#);

    assert_eq!(same_with_spaces.unwrap(), Queued::AlreadyThere);
    assert!(matches!(different, Err(Error::PromptIdInUse(id)) if id == prompt));
}

#[test]
fn withdrawing_can_be_repeated_but_not_after_the_agent_has_the_prompt() {
    let test = TestLog::new();
    let chat = test.new_chat();
    let prompt = PromptId::generate();
    let running = PromptId::generate();
    queue(&test, chat, prompt).unwrap();
    queue(&test, chat, running).unwrap();
    test.append(chat, &[accepted(running)]);
    withdraw(&test, chat, prompt).unwrap();

    assert_eq!(
        withdraw(&test, chat, prompt).unwrap(),
        Withdrawn::AlreadyDone
    );
    assert!(matches!(
        withdraw(&test, chat, running),
        Err(Error::PromptAlreadyAccepted(_))
    ));
    assert!(matches!(
        withdraw(&test, chat, PromptId::generate()),
        Err(Error::PromptNotQueued(_))
    ));
}

#[test]
fn a_prompt_is_accepted_only_once() {
    let test = TestLog::new();
    let chat = test.new_chat();
    let prompt = PromptId::generate();
    queue(&test, chat, prompt).unwrap();
    test.append(chat, &[accepted(prompt)]);

    let again = test
        .log
        .append(chat, Term::FIRST, NOW, &[accepted(prompt)], None);

    assert!(matches!(again, Err(Error::PromptNotQueued(_))));
}

#[test]
fn a_prompt_whose_turn_was_cut_off_can_be_withdrawn_and_the_call_repeated() {
    let test = TestLog::new();
    let chat = test.new_chat();
    let prompt = PromptId::generate();
    queue(&test, chat, prompt).unwrap();
    test.append(
        chat,
        &[
            starting(),
            ready(),
            accepted(prompt),
            exited(ExitCause::Crashed),
        ],
    );

    assert!(matches!(
        withdraw(&test, chat, prompt),
        Ok(Withdrawn::New(_))
    ));
    assert_eq!(
        withdraw(&test, chat, prompt).unwrap(),
        Withdrawn::AlreadyDone
    );
    assert_eq!(test.state(chat).interrupted, None);
}

#[test]
fn an_update_that_can_read_more_finds_prompts_saved_before_it() {
    let test = TestLog::new();
    let chat = test.new_chat();
    let prompt = PromptId::generate();
    queue(&test, chat, prompt).unwrap();
    let folder = test.close();
    rusqlite::Connection::open(folder.path().join("log.db"))
        .unwrap()
        .execute_batch("UPDATE entries SET prompt = NULL; UPDATE chats SET state_version = 0;")
        .unwrap();

    let test = TestLog::open(folder);

    assert_eq!(queue(&test, chat, prompt).unwrap(), Queued::AlreadyThere);
}
