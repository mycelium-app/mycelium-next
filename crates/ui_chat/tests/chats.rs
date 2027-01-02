#![allow(clippy::unwrap_used)]

mod support;

use std::{
    collections::BTreeSet,
    pin::pin,
    task::{Context, Waker},
};

use gpui_kit::{Entity, ImageFormat, TestAppContext};
use runtime_client::Update;
use runtime_protocol::{
    client::RequestError,
    command::{ChatSummary, Command, CommandError, ErrorReason, FromServer, Reply},
    git::Repository,
    id::{ChatId, GitToolId, Position, PromptId, RouteId, Tag, Term, Timestamp},
    log::{ChatCreated, ChatFolder, Entry, Event, PromptQueued, RouteChanged, Status},
};
use support::{Runtime, red_image, refused, summary, write};
use ui_chat::{
    chats::{Action, ChatSetup, Chats, NewPlace, Problem, Refused},
    images::{Message, Picture},
    outbox::Outbox,
    transcript::Delivery,
};

fn titles(chats: &Entity<Chats>, cx: &mut TestAppContext) -> Vec<String> {
    chats.read_with(cx, |chats, _| {
        let list = chats.list().unwrap();
        list.filter_map(|chat| chat.title.clone()).collect()
    })
}

fn delivery(chats: &Entity<Chats>, cx: &mut TestAppContext) -> Delivery {
    chats.read_with(cx, |chats, _| {
        let chat = chats.chat(chats.current().unwrap()).unwrap();
        chat.transcript.waiting()[0].delivery.clone()
    })
}

#[gpui_kit::test]
fn a_new_chat_shows_before_runtime_has_answered(cx: &mut TestAppContext) {
    let (mut runtime, chats) = Runtime::new(cx);
    runtime.connect(vec![summary("Older")], cx);

    chats.update(cx, |chats, cx| write(chats, "Hello", cx));

    assert_eq!(titles(&chats, cx), ["Hello", "Older"]);
    assert_eq!(delivery(&chats, cx), Delivery::Sending);
    let (start, _start_answer) = runtime.asked();
    let (send, _send_answer) = runtime.asked();
    assert!(matches!(start, Command::StartChat(start) if start.tags.len() == 1));
    assert!(matches!(send, Command::SendPrompt { .. }));
}

#[gpui_kit::test]
fn a_new_chat_carries_the_repository_of_its_place(cx: &mut TestAppContext) {
    let (mut runtime, chats) = Runtime::new(cx);
    runtime.connect(Vec::new(), cx);
    let repository = Repository {
        tool: GitToolId::generate(),
        address: "https://git.example.com/sam/harvest".to_owned(),
    };
    let new = ChatSetup {
        group: None,
        route: RouteId::generate(),
        agent: None,
        place: NewPlace {
            folder: ChatFolder::Throwaway,
            machine: None,
            tags: BTreeSet::new(),
            repository: Some(repository.clone()),
        },
        policy: None,
        limits: Default::default(),
    };

    chats.update(cx, |chats, cx| chats.send_first("Clone it".into(), new, cx));

    let (command, _answer) = runtime.asked();
    let Command::StartChat(start) = command else {
        panic!("not a new chat");
    };
    assert_eq!(start.repository, Some(repository));
}

#[gpui_kit::test]
fn a_chat_that_cannot_start_says_why_and_can_be_sent_again(cx: &mut TestAppContext) {
    let (mut runtime, chats) = Runtime::new(cx);
    runtime.connect(Vec::new(), cx);
    chats.update(cx, |chats, cx| write(chats, "Hello", cx));
    let (first_start, answer) = runtime.asked();
    runtime.asked();

    answer.send(refused("No agent is signed in")).unwrap();
    cx.run_until_parked();
    assert_eq!(
        delivery(&chats, cx),
        Delivery::Refused("No agent is signed in".into())
    );
    let status = chats.read_with(cx, |chats, _| {
        let mut list = chats.list().unwrap();
        list.next().unwrap().status
    });
    assert_eq!(status, Status::Failed);
    chats.update(cx, |chats, cx| {
        let id = chats.current().unwrap();
        let prompt = chats.chat(id).unwrap().transcript.waiting()[0].id;
        chats.send_again(id, prompt, cx);
    });

    assert_eq!(delivery(&chats, cx), Delivery::Sending);
    assert_eq!(runtime.asked().0, first_start);
}

#[gpui_kit::test]
fn a_prompt_cut_off_by_a_lost_connection_is_repeated(cx: &mut TestAppContext) {
    let (mut runtime, chats) = Runtime::new(cx);
    runtime.connect(Vec::new(), cx);
    chats.update(cx, |chats, cx| write(chats, "Hello", cx));
    let (start, start_answer) = runtime.asked();
    let (send, send_answer) = runtime.asked();
    start_answer.send(Err(RequestError::Disconnected)).unwrap();
    send_answer.send(Err(RequestError::Disconnected)).unwrap();
    cx.run_until_parked();

    runtime.connect(Vec::new(), cx);

    assert_eq!(titles(&chats, cx), ["Hello"]);
    assert_eq!(runtime.asked().0, start);
    assert_eq!(runtime.asked().0, send);
}

#[gpui_kit::test]
fn a_chat_that_cannot_be_deleted_comes_back_with_the_reason(cx: &mut TestAppContext) {
    let (mut runtime, chats) = Runtime::new(cx);
    let kept = summary("Kept");
    let id = kept.chat;
    runtime.connect(vec![kept], cx);
    let mut refusals = cx.events::<Refused, _>(&chats);

    chats.update(cx, |chats, cx| chats.act(Action::Delete(id), cx));
    assert!(titles(&chats, cx).is_empty());
    runtime
        .asked()
        .1
        .send(refused("Another machine has it"))
        .unwrap();
    cx.run_until_parked();

    assert_eq!(titles(&chats, cx), ["Kept"]);
    let refusal = refusals.try_recv().unwrap();
    assert_eq!(refusal.message, "Another machine has it");
}

#[gpui_kit::test]
fn a_chat_deleted_elsewhere_closes(cx: &mut TestAppContext) {
    let (mut runtime, chats) = Runtime::new(cx);
    let older = summary("Older");
    let chat = older.chat;
    runtime.connect(vec![older], cx);
    chats.update(cx, |chats, cx| chats.open(chat, cx));

    let gone = CommandError {
        reason: ErrorReason::ChatNotFound,
        message: "There is no such chat".to_owned(),
    };
    runtime
        .asked()
        .1
        .send(Err(RequestError::Refused(gone)))
        .unwrap();
    cx.run_until_parked();

    assert_eq!(chats.read_with(cx, |chats, _| chats.current()), None);
    assert!(titles(&chats, cx).is_empty());
}

#[gpui_kit::test]
fn a_status_that_overtakes_the_answer_to_following_is_kept(cx: &mut TestAppContext) {
    let (mut runtime, chats) = Runtime::new(cx);
    let older = summary("Older");
    let chat = older.chat;
    runtime.connect(vec![older], cx);
    chats.update(cx, |chats, cx| chats.open(chat, cx));
    let (_, answer) = runtime.asked();
    let working = FromServer::StatusChanged {
        chat,
        status: Status::Working,
        waits_for: None,
        progress: None,
    };

    runtime.updates.send(Update::Message(working)).unwrap();
    cx.run_until_parked();
    let earlier = Reply::Following {
        newest: None,
        status: Status::Idle,
        progress: None,
        context: None,
    };
    answer.send(Ok(earlier)).unwrap();
    cx.run_until_parked();

    let status = chats.read_with(cx, |chats, _| chats.chat(chat).unwrap().status);
    assert_eq!(status, Status::Working);
}

#[gpui_kit::test]
fn a_new_chat_that_overtakes_the_list_is_kept(cx: &mut TestAppContext) {
    let (mut runtime, chats) = Runtime::new(cx);
    runtime.updates.send(Update::Connected).unwrap();
    cx.run_until_parked();
    let (_, answer) = runtime.asked();

    let added = FromServer::ChatChanged(summary("Newer"));
    runtime.updates.send(Update::Message(added)).unwrap();
    cx.run_until_parked();
    answer.send(Ok(Reply::Chats(Vec::new()))).unwrap();
    cx.run_until_parked();

    assert_eq!(titles(&chats, cx), ["Newer"]);
}

#[gpui_kit::test]
fn messages_written_while_runtime_is_down_survive_closing_the_app(cx: &mut TestAppContext) {
    let (mut runtime, chats) = Runtime::new(cx);
    chats.update(cx, |chats, cx| {
        write(chats, "Hello", cx);
        write(chats, "And another thing", cx);
    });
    assert!(runtime.requests.try_recv().is_err());
    cx.run_until_parked();
    drop(chats);

    let (mut runtime, chats) = Runtime::with_unsent(runtime.unsent, cx);
    assert_eq!(titles(&chats, cx), ["Hello"]);
    runtime.connect(Vec::new(), cx);

    let asked: Vec<Command> = [(); 4].map(|()| runtime.asked().0).into();
    assert!(matches!(asked[0], Command::StartChat(_)));
    assert_eq!(asked[0], asked[2]);
    let sent = [&asked[1], &asked[3]].map(|command| match command {
        Command::SendPrompt { content, .. } => content.as_str().contains("Hello"),
        _ => panic!("not a prompt: {command:?}"),
    });
    assert_eq!(sent, [true, false]);
}

#[gpui_kit::test]
fn an_unsent_message_is_shown_when_its_chat_is_gone(cx: &mut TestAppContext) {
    let (mut runtime, chats) = Runtime::new(cx);
    let older = summary("Older");
    let chat = older.chat;
    runtime.connect(vec![older], cx);
    let mut problems = cx.events::<Problem, _>(&chats);
    chats.update(cx, |chats, cx| {
        chats.open(chat, cx);
        write(chats, "Hello", cx);
    });

    let deleted = FromServer::ChatGone { chat };
    runtime.updates.send(Update::Message(deleted)).unwrap();
    cx.run_until_parked();

    assert_eq!(problems.try_recv().unwrap().message, "Hello");
}

#[gpui_kit::test]
fn a_chat_runtime_already_started_is_listed_once_and_followed(cx: &mut TestAppContext) {
    let (runtime, chats) = Runtime::new(cx);
    chats.update(cx, |chats, cx| write(chats, "Hello", cx));
    cx.run_until_parked();
    let chat = chats.read_with(cx, |chats, _| chats.current().unwrap());
    drop(chats);
    let (mut runtime, chats) = Runtime::with_unsent(runtime.unsent, cx);
    let mut started = summary("Hello");
    started.chat = chat;

    runtime.connect(vec![started], cx);

    assert_eq!(titles(&chats, cx), ["Hello"]);
    let asked: Vec<Command> = [(); 3].map(|()| runtime.asked().0).into();
    assert!(matches!(asked[2], Command::Follow { chat: followed, .. } if followed == chat));
}

#[gpui_kit::test]
fn a_message_in_a_chat_that_someone_else_starts_waits_for_the_start(cx: &mut TestAppContext) {
    let (mut runtime, chats) = Runtime::new(cx);
    runtime.connect(Vec::new(), cx);
    let mut started = summary("Release captain");
    let chat = started.chat;
    started.tags = [Tag::new("chat")].into();
    chats.update(cx, |chats, cx| {
        chats.open_awaited(chat, cx);
        write(chats, "Hello", cx);
    });
    cx.run_until_parked();
    assert!(runtime.requests.try_recv().is_err());
    let awaited = chats.read_with(cx, |chats, _| chats.awaited().collect::<Vec<_>>());
    assert_eq!(awaited, [(chat, true)]);

    let changed = FromServer::ChatChanged(started);
    runtime.updates.send(Update::Message(changed)).unwrap();
    cx.run_until_parked();
    let (follow, _follow_answer) = runtime.asked();
    let (send, _send_answer) = runtime.asked();
    assert!(matches!(follow, Command::Follow { chat: followed, .. } if followed == chat));
    assert!(matches!(send, Command::SendPrompt { chat: to, .. } if to == chat));
}

#[gpui_kit::test]
fn a_message_in_a_chat_that_nobody_could_start_can_be_sent_again(cx: &mut TestAppContext) {
    let (mut runtime, chats) = Runtime::new(cx);
    runtime.connect(Vec::new(), cx);
    let chat = ChatId::generate();
    chats.update(cx, |chats, cx| {
        chats.open_awaited(chat, cx);
        write(chats, "Hello", cx);
        chats.refuse_awaited(chat, "orion is offline", cx);
    });

    let refused = Delivery::Refused("orion is offline".to_owned());
    assert_eq!(delivery(&chats, cx), refused);
    let prompt = chats.read_with(cx, |chats, _| {
        chats.chat(chat).unwrap().transcript.waiting()[0].id
    });
    chats.update(cx, |chats, cx| chats.send_again(chat, prompt, cx));
    let awaited = chats.read_with(cx, |chats, _| chats.awaited().collect::<Vec<_>>());
    assert_eq!(awaited, [(chat, true)]);
}

#[gpui_kit::test]
fn a_message_goes_along_when_another_chat_is_started_instead(cx: &mut TestAppContext) {
    let (mut runtime, chats) = Runtime::new(cx);
    let mut started = summary("Release captain");
    started.tags = [Tag::new("chat")].into();
    let new = started.chat;
    runtime.connect(vec![started], cx);
    let chat = ChatId::generate();
    chats.update(cx, |chats, cx| {
        chats.open_awaited(chat, cx);
        write(chats, "Hello", cx);
        chats.replace(chat, new, cx);
    });
    cx.run_until_parked();

    let (follow, _follow_answer) = runtime.asked();
    let (send, _send_answer) = runtime.asked();
    assert!(matches!(follow, Command::Follow { chat: followed, .. } if followed == new));
    assert!(matches!(send, Command::SendPrompt { chat: to, .. } if to == new));
    chats.read_with(cx, |chats, _| {
        assert_eq!(chats.current(), Some(new));
        assert!(chats.chat(chat).is_none());
        assert_eq!(chats.awaited().count(), 0);
    });
}

#[gpui_kit::test]
fn a_new_chat_takes_the_route_that_follows_its_start_at_once(cx: &mut TestAppContext) {
    let (mut runtime, chats) = Runtime::new(cx);
    runtime.connect(Vec::new(), cx);
    chats.update(cx, |chats, cx| write(chats, "Hello", cx));
    let (command, _answer) = runtime.asked();
    let Command::StartChat(start) = command else {
        panic!("not a new chat");
    };
    let created = ChatCreated {
        group: start.group,
        folder: start.folder,
        tags: start.tags,
        route: start.route,
        agent: start.agent,
        limits: start.limits,
    };
    let changed = RouteChanged {
        route: Some(RouteId::generate()),
        agent: None,
    };

    let events = [Event::from(created), Event::from(changed.clone())];
    let entries = (1..).zip(events).map(|(position, event)| Entry {
        position: Position(position),
        term: Term::FIRST,
        at: Timestamp(0),
        kind: event.kind().to_owned(),
        data: event.data().unwrap(),
    });
    let entries = FromServer::Entries {
        chat: start.chat,
        entries: entries.collect(),
    };
    runtime.updates.send(Update::Message(entries)).unwrap();
    cx.run_until_parked();

    let next = chats.read_with(cx, |chats, _| {
        chats.chat(start.chat).unwrap().next_route().cloned()
    });
    assert_eq!(next, Some(changed));
}

#[gpui_kit::test]
fn a_message_runtime_has_logged_is_no_longer_kept(cx: &mut TestAppContext) {
    let (mut runtime, chats) = Runtime::new(cx);
    let older = summary("Older");
    let chat = older.chat;
    runtime.connect(vec![older], cx);
    chats.update(cx, |chats, cx| {
        chats.open(chat, cx);
        write(chats, "Hello", cx);
    });
    runtime.asked();
    let (
        Command::SendPrompt {
            prompt, content, ..
        },
        _answer,
    ) = runtime.asked()
    else {
        panic!("not a prompt");
    };
    cx.run_until_parked();
    let kept = |runtime: &Runtime| std::fs::read_dir(runtime.unsent.path()).unwrap().count();
    assert_eq!(kept(&runtime), 1);

    let event = Event::from(PromptQueued { prompt, content });
    let entry = Entry {
        position: Position(1),
        term: Term::FIRST,
        at: Timestamp(0),
        kind: event.kind().to_owned(),
        data: event.data().unwrap(),
    };
    let entries = FromServer::Entries {
        chat,
        entries: vec![entry],
    };
    runtime.updates.send(Update::Message(entries)).unwrap();
    cx.run_until_parked();

    assert_eq!(kept(&runtime), 0);
}

#[gpui_kit::test]
fn a_refused_message_waits_for_the_person_after_reopening(cx: &mut TestAppContext) {
    let (mut runtime, chats) = Runtime::new(cx);
    runtime.connect(Vec::new(), cx);
    chats.update(cx, |chats, cx| write(chats, "Hello", cx));
    let (_, answer) = runtime.asked();
    answer.send(refused("No agent is signed in")).unwrap();
    cx.run_until_parked();
    drop(chats);

    let (mut runtime, chats) = Runtime::with_unsent(runtime.unsent, cx);
    runtime.connect(Vec::new(), cx);
    assert!(runtime.requests.try_recv().is_err());
    chats.update(cx, |chats, cx| {
        let id = chats.list().unwrap().next().unwrap().chat;
        let prompt = chats.chat(id).unwrap().transcript.waiting()[0].id;
        chats.discard(id, prompt, cx);
    });
    cx.run_until_parked();

    assert!(titles(&chats, cx).is_empty());
    let (_, chats) = Runtime::with_unsent(runtime.unsent, cx);
    assert!(chats.read_with(cx, |chats, _| chats.list().is_none()));
}

#[gpui_kit::test]
fn a_disk_that_takes_no_messages_is_reported_once(cx: &mut TestAppContext) {
    let (runtime, chats) = Runtime::new(cx);
    let mut problems = cx.events::<Problem, _>(&chats);
    std::fs::remove_dir(runtime.unsent.path()).unwrap();

    for _ in 0..2 {
        chats.update(cx, |chats, cx| write(chats, "Hello", cx));
        cx.run_until_parked();
    }

    let title = problems.try_recv().unwrap().title;
    assert_eq!(title, "Messages are not being kept on disk");
    assert!(problems.try_recv().is_err());
}

#[gpui_kit::test]
fn closing_the_app_leaves_the_newest_messages_to_be_saved(cx: &mut TestAppContext) {
    let unsent = tempfile::tempdir().unwrap();
    let (runtime, chats, saving) = Runtime::with_slow_disk(unsent, cx);
    let mut saving = pin!(saving);
    let mut disk_is_free = || {
        saving
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
    };
    chats.update(cx, |chats, cx| {
        write(chats, "Given up", cx);
        let chat = chats.current().unwrap();
        let prompt = chats.chat(chat).unwrap().transcript.waiting()[0].id;
        write(chats, "Kept", cx);
        chats.discard(chat, prompt, cx);
    });
    assert!(disk_is_free().is_pending());
    chats.update(cx, |chats, cx| write(chats, "Last", cx));

    cx.quit();

    assert!(disk_is_free().is_ready());
    let (left, _) = Outbox::open(runtime.unsent.path().to_owned()).unwrap();
    let left: Vec<&str> = left.unsent.iter().map(|unsent| &*unsent.text).collect();
    assert_eq!(left, ["Kept", "Last"]);
}

#[gpui_kit::test]
fn an_unsent_image_survives_closing_the_app_and_a_refusal(cx: &mut TestAppContext) {
    let (mut runtime, chats) = Runtime::new(cx);
    let older = summary("Older");
    let chat = older.chat;
    runtime.connect(vec![older.clone()], cx);
    let message = Message {
        text: "What is this?".to_owned(),
        images: vec![Picture::new(red_image(ImageFormat::Png))],
    };
    chats.update(cx, |chats, cx| {
        chats.open(chat, cx);
        chats.send(chat, message.clone(), cx);
    });
    let _follow = runtime.asked();
    let (_, answer) = runtime.asked();
    answer.send(refused("No agent is signed in")).unwrap();
    cx.run_until_parked();
    drop(chats);

    let (mut runtime, chats) = Runtime::with_unsent(runtime.unsent, cx);
    let prompt = chats.read_with(cx, |chats, _| {
        let waiting = &chats.chat(chat).unwrap().transcript.waiting()[0];
        assert_eq!(waiting.message, message);
        waiting.id
    });
    runtime.connect(vec![older], cx);
    chats.update(cx, |chats, cx| chats.send_again(chat, prompt, cx));
    let content = std::iter::repeat_with(|| runtime.asked().0).find_map(|command| match command {
        Command::SendPrompt { content, .. } => Some(content),
        _ => None,
    });
    assert_eq!(Message::read(&content.unwrap()), message);
}

#[test]
fn a_message_kept_by_an_older_app_is_still_read() {
    let folder = tempfile::tempdir().unwrap();
    let (prompt, chat) = (PromptId::generate(), ChatId::generate());
    let old = serde_json::json!({
        "prompt": prompt, "chat": chat, "start": null, "text": "Hello", "refused": null,
    });
    let file = folder.path().join(format!("{prompt}.json"));
    std::fs::write(file, old.to_string()).unwrap();
    let (outbox, _saving) = Outbox::open(folder.path().to_owned()).unwrap();
    assert_eq!(outbox.unsent[0].text, "Hello");
    assert!(outbox.unsent[0].images.is_empty());
}

fn archived(chats: &Entity<Chats>, chat: ChatId, cx: &mut TestAppContext) -> Option<bool> {
    cx.run_until_parked();
    chats.read_with(cx, |chats, _| chats.archived(chats.summary(chat).unwrap()))
}

#[gpui_kit::test]
fn a_message_restores_an_archived_chat_at_once(cx: &mut TestAppContext) {
    let (mut runtime, chats) = Runtime::new(cx);
    let mut older = summary("Older");
    older.archived = true;
    let chat = older.chat;
    runtime.connect(vec![older.clone()], cx);
    chats.update(cx, |chats, cx| chats.open(chat, cx));
    runtime.asked();
    assert_eq!(archived(&chats, chat, cx), Some(true));

    chats.update(cx, |chats, cx| write(chats, "Hello", cx));
    assert_eq!(archived(&chats, chat, cx), Some(false));
    let (command, answer) = runtime.asked();
    assert!(matches!(command, Command::SendPrompt { .. }));
    let on_its_way = FromServer::ChatChanged(older);
    runtime.updates.send(Update::Message(on_its_way)).unwrap();
    assert_eq!(archived(&chats, chat, cx), Some(false));

    answer.send(Ok(Reply::Done)).unwrap();
    assert_eq!(archived(&chats, chat, cx), Some(false));
    assert!(runtime.requests.try_recv().is_err());
}

#[gpui_kit::test]
fn a_refused_message_leaves_its_chat_archived_until_it_is_sent_again(cx: &mut TestAppContext) {
    let (mut runtime, chats) = Runtime::new(cx);
    let mut older = summary("Older");
    older.archived = true;
    let chat = older.chat;
    runtime.connect(vec![older], cx);
    chats.update(cx, |chats, cx| chats.open(chat, cx));
    runtime.asked();

    chats.update(cx, |chats, cx| write(chats, "Hello", cx));
    runtime.asked().1.send(refused("The disk is full")).unwrap();
    assert_eq!(archived(&chats, chat, cx), Some(true));

    chats.update(cx, |chats, cx| {
        let prompt = chats.chat(chat).unwrap().transcript.waiting()[0].id;
        chats.send_again(chat, prompt, cx);
    });
    assert_eq!(archived(&chats, chat, cx), Some(false));
}

#[gpui_kit::test]
fn a_chat_moves_up_with_a_message_and_a_finished_turn_only(cx: &mut TestAppContext) {
    let (mut runtime, chats) = Runtime::new(cx);
    let at = |title: &str, last_active: u64| ChatSummary {
        last_active: Timestamp(last_active),
        ..summary(title)
    };
    let (first, second, third) = (at("First", 3), at("Second", 2), at("Third", 1));
    runtime.connect(vec![third.clone(), first.clone(), second.clone()], cx);
    assert_eq!(titles(&chats, cx), ["First", "Second", "Third"]);

    let chat = third.chat;
    let changed = |summary: ChatSummary, cx: &mut TestAppContext| {
        let changed = Update::Message(FromServer::ChatChanged(summary));
        runtime.updates.send(changed).unwrap();
        cx.run_until_parked();
    };
    let status = Status::Working;
    let working = ChatSummary { status, ..third };
    changed(working.clone(), cx);
    let written = FromServer::StatusChanged {
        chat,
        status,
        waits_for: None,
        progress: None,
    };
    runtime.updates.send(Update::Message(written)).unwrap();
    cx.run_until_parked();
    assert_eq!(titles(&chats, cx), ["First", "Second", "Third"]);

    let ended = ChatSummary {
        status: Status::Idle,
        last_active: Timestamp(4),
        ..working
    };
    changed(ended, cx);
    assert_eq!(titles(&chats, cx), ["Third", "First", "Second"]);

    chats.update(cx, |chats, cx| {
        chats.open(second.chat, cx);
        write(chats, "Hello", cx);
    });
    assert_eq!(titles(&chats, cx), ["Second", "Third", "First"]);
    changed(second, cx);
    assert_eq!(titles(&chats, cx), ["Second", "Third", "First"]);

    let (command, _) = runtime.asked();
    assert!(matches!(command, Command::Follow { .. }));
    runtime.asked().1.send(refused("The disk is full")).unwrap();
    cx.run_until_parked();
    assert_eq!(titles(&chats, cx), ["Third", "First", "Second"]);
}

#[gpui_kit::test]
fn a_watched_chat_is_followed_once_and_does_not_open(cx: &mut TestAppContext) {
    let (mut runtime, chats) = Runtime::new(cx);
    let older = summary("Older");
    let chat = older.chat;
    runtime.connect(vec![older], cx);

    chats.update(cx, |chats, cx| {
        chats.watch(chat, cx);
        chats.watch(chat, cx);
        chats.open(chat, cx);
        chats.write_new(cx);
        chats.watch(chat, cx);
    });

    let (command, _) = runtime.asked();
    assert!(matches!(command, Command::Follow { chat: followed, .. } if followed == chat));
    assert!(runtime.requests.try_recv().is_err());
    chats.read_with(cx, |chats, _| {
        assert_eq!(chats.current(), None);
        assert!(chats.chat(chat).is_some());
    });
}
