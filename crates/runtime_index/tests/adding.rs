#![allow(clippy::unwrap_used)]

mod support;

use runtime_protocol::{
    id::Mark,
    log::{AgentExited, Entry, ExitCause, WithdrawnBy},
    search::Source,
};
use serde_json::{Value, json};
use support::*;

#[test]
fn the_index_goes_on_where_it_stopped_after_a_restart() {
    let test = TestIndex::new();
    let mut chat = Chat::new();
    chat.agent_says("m1", "The light");
    test.add(&chat);
    let before = chat.newest();
    chat.agent_says("m1", "house is north");

    let test = TestIndex::open(test.close());
    assert_eq!(test.index.read_to(chat.id).unwrap(), before);
    assert_eq!(
        test.index.chats().unwrap(),
        [(chat.id, before.unwrap())].into()
    );
    test.add(&chat);

    let found = test.search("lighthouse north");
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].extract.text, "The lighthouse is north");
}

#[test]
fn a_page_that_comes_again_changes_nothing() {
    let test = TestIndex::new();
    let mut chat = Chat::new();
    chat.agent_says("m1", "light");
    chat.agent_says("m1", "house");
    test.add(&chat);
    let before = test.search("lighthouse");
    let first = Some(chat.entries[0].mark());

    for (from, entries) in [
        (None, &chat.entries[..]),
        (None, &chat.entries[..2]),
        (first, &chat.entries[1..]),
        (chat.newest(), &chat.entries[..0]),
    ] {
        let next = test.index.add(chat.id, None, from, from, entries);
        assert_eq!(next.unwrap(), chat.newest());
        assert_eq!(test.search("lighthouse"), before);
    }

    chat.agent_says("m1", " north");
    test.add(&chat);
    assert_eq!(test.search("lighthouse north").len(), 1);
}

#[test]
fn a_page_from_further_on_is_not_added() {
    let test = TestIndex::new();
    let mut chat = Chat::new();
    test.add(&chat);
    let first = chat.newest();
    let skipped = Some(chat.person_says("lost"));
    chat.person_says("harbour");
    let (_, rest) = chat.page(skipped);

    let next = test.index.add(chat.id, None, skipped, skipped, rest);
    assert_eq!(next.unwrap(), first);

    let unknown = Chat::new();
    let next = test.index.add(unknown.id, None, skipped, skipped, rest);
    assert_eq!(next.unwrap(), None);
    assert!(!test.finds("harbour"));
}

#[test]
fn what_another_owner_replaced_is_no_longer_found() {
    let test = TestIndex::new();
    let mut old = Chat::new();
    old.person_says("shared");
    let kept = old.entries.len();
    old.person_says("harbour");
    test.add(&old);
    let mut new = old.taken_over_after(kept);
    new.person_says("lighthouse");

    let shared = Some(new.entries[kept - 1].mark());
    let (_, entries) = new.page(shared);
    let next = test
        .index
        .add(new.id, None, old.newest(), shared, entries)
        .unwrap();
    assert_eq!(next, None);
    assert!(!test.finds("harbour"));

    test.add(&new);
    assert!(test.finds("shared") && test.finds("lighthouse"));

    let late = test.index.add(old.id, None, None, None, &old.entries);
    assert_eq!(late.unwrap(), new.newest());
    assert!(!test.finds("harbour"));
}

#[test]
fn a_line_that_comes_back_replaces_the_one_that_was_read() {
    let test = TestIndex::new();
    let mut first = Chat::new();
    first.person_says("shared");
    let kept = first.entries.len();
    for _ in 0..5 {
        first.person_says("harbour");
    }

    let mut left_behind = first.taken_over_after(kept);
    left_behind.person_says("lighthouse");
    test.add(&left_behind);
    first.term = left_behind.term;
    let mut third = first.taken_over_after(first.entries.len());
    third.person_says("beacon");

    let shared = Some(third.entries[kept - 1].mark());
    let older_term_only = &third.entries[kept..kept + 3];
    let from = left_behind.newest();
    let next = test
        .index
        .add(third.id, None, from, shared, older_term_only)
        .unwrap();
    assert_eq!(next, None);

    test.add(&third);
    assert!(!test.finds("lighthouse"));
    assert!(test.finds("harbour") && test.finds("beacon"));
}

#[test]
fn a_takeover_after_the_last_entry_that_was_read_removes_nothing() {
    let test = TestIndex::new();
    let mut old = Chat::new();
    let asked = old.person_says("harbour");
    test.add(&old);
    let mut new = old.taken_over_after(old.entries.len());
    new.person_says("lighthouse");

    test.add(&new);

    assert_eq!(test.search("harbour")[0].entry, asked);
    assert!(test.finds("lighthouse"));
}

#[test]
fn a_prompt_id_that_is_queued_twice_does_not_stop_the_chat() {
    let test = TestIndex::new();
    let mut chat = Chat::new();
    chat.queue("harbour");
    let again = chat.entries.last().unwrap().read().unwrap().unwrap();
    chat.push(again);
    chat.person_says("lighthouse");

    test.add(&chat);

    assert_eq!(test.search("harbour").len(), 2);
    assert!(test.finds("lighthouse"));
}

#[test]
fn a_prompt_that_a_person_took_back_is_no_longer_found() {
    let test = TestIndex::new();
    let mut chat = Chat::new();
    let (taken_back, _) = chat.queue("harbour");
    let (refused, _) = chat.queue("lighthouse");
    let (interrupted, _) = chat.queue("beacon");
    test.add(&chat);
    assert!(test.finds("harbour"));

    chat.withdraw(taken_back, WithdrawnBy::Person);
    chat.withdraw(refused, WithdrawnBy::Agent);
    chat.accept(interrupted);
    chat.withdraw(interrupted, WithdrawnBy::Person);
    test.add(&chat);

    assert!(!test.finds("harbour"));
    assert!(test.finds("lighthouse"));
    assert!(test.finds("beacon"));
}

#[test]
fn an_agent_can_replace_or_clear_its_message() {
    let test = TestIndex::new();
    let mut chat = Chat::new();
    let whole = |content: Value| json!({ "sessionUpdate": "agent_message", "messageId": "m1", "content": content });
    chat.agent_says("m1", "harbour");
    test.add(&chat);

    chat.update(whole(json!([
        { "type": "text", "text": "light" },
        { "type": "text", "text": "beacon" },
    ])));
    chat.update(json!({ "sessionUpdate": "agent_message", "messageId": "m1" }));
    test.add(&chat);
    assert!(!test.finds("harbour"));
    assert!(test.finds("light beacon"));

    chat.update(whole(json!(null)));
    test.add(&chat);
    assert!(!test.finds("beacon"));
}

#[test]
fn an_id_used_again_after_the_agent_ended_begins_another_message() {
    let started = |chat: &mut Chat| chat.start_agent();
    let exited = |chat: &mut Chat| {
        chat.push(AgentExited {
            cause: ExitCause::Crashed,
            detail: "It stopped".to_owned(),
        })
    };
    let moved = |chat: &mut Chat| {
        *chat = chat.taken_over_after(chat.entries.len());
        chat.newest().unwrap()
    };
    let ends: [fn(&mut Chat) -> Mark; 3] = [started, exited, moved];
    for end in ends {
        let test = TestIndex::new();
        let mut chat = Chat::new();
        let first = chat.agent_says("m1", "harbour");
        end(&mut chat);
        let second = chat.agent_says("m1", "lighthouse");
        test.add(&chat);

        assert_eq!(test.search("harbour")[0].entry, first);
        assert_eq!(test.search("lighthouse")[0].entry, second);
    }
}

#[test]
fn only_the_newest_title_is_found() {
    let test = TestIndex::new();
    let mut chat = Chat::new();
    let title = |title: Value| json!({ "sessionUpdate": "session_info_update", "title": title });
    chat.update(title(json!("harbour")));
    test.add(&chat);
    chat.update(title(json!("lighthouse")));
    chat.update(json!({ "sessionUpdate": "session_info_update", "updatedAt": null }));
    test.add(&chat);

    assert!(!test.finds("harbour"));
    assert_eq!(test.search("lighthouse")[0].source, Source::Title);

    chat.update(title(json!(null)));
    test.add(&chat);
    assert!(!test.finds("lighthouse"));
}

#[test]
fn an_entry_of_an_unknown_kind_is_passed_over() {
    let test = TestIndex::new();
    let mut chat = Chat::new();
    let mark = chat.person_says("harbour");
    chat.entries.push(Entry {
        position: chat.newest().unwrap().position.next(),
        term: mark.term,
        at: chat.entries[0].at,
        kind: "from_the_future".to_owned(),
        data: raw(&json!({})),
    });
    chat.person_says("lighthouse");

    test.add(&chat);

    assert!(test.finds("harbour") && test.finds("lighthouse"));
}
