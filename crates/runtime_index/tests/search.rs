#![allow(clippy::unwrap_used)]

mod support;

use runtime_index::Among;
use runtime_protocol::{id::GroupId, log::AcpSide, search::Source};
use serde_json::json;
use support::*;

fn index_of(texts: &[&str]) -> TestIndex {
    let test = TestIndex::new();
    for text in texts {
        let mut chat = Chat::new();
        chat.person_says(text);
        test.add(&chat);
    }

    test
}

#[test]
fn messages_and_titles_are_found_where_they_began() {
    let test = TestIndex::new();
    let mut chat = Chat::new();
    let asked = chat.person_says("Where is the harbour?");
    let answered = chat.agent_says("m1", "The harbour is ");
    chat.agent_says("m1", "north of the lighthouse.");
    let titled = chat.update(json!({
        "sessionUpdate": "session_info_update",
        "title": "Finding the harbour",
    }));
    test.add(&chat);

    let found = test.search("harbour");

    let places: Vec<_> = found.iter().map(|it| (it.source, it.entry)).collect();
    assert_eq!(
        places,
        [
            (Source::Title, titled),
            (Source::Agent, answered),
            (Source::Person, asked),
        ]
    );
    assert!(found.iter().all(|it| it.chat == chat.id));
    assert_eq!(found[1].at.0, 1_000 + answered.position.0);
    assert_eq!(
        found[1].extract.text,
        "The harbour is north of the lighthouse."
    );
}

#[test]
fn accents_and_capitals_make_no_difference() {
    let test = index_of(&["Le Café est fermé", "The cafe\u{301} is closed", "Ein CAFE"]);

    for text in ["café", "CAFE", "cafe\u{301}"] {
        assert_eq!(test.search(text).len(), 3, "{text}");
    }

    assert_eq!(matched(&test.search("ferme")[0]), ["fermé"]);
}

#[test]
fn a_word_cut_short_finds_the_whole_word_from_its_start() {
    let test = index_of(&["The lighthouse"]);

    let found = test.search("ligh");

    assert_eq!(matched(&found[0]), ["lighthouse"]);
    assert!(!test.finds("house"));
}

#[test]
fn every_word_has_to_be_there_in_any_order() {
    let test = index_of(&["The harbour is north"]);

    assert_eq!(
        matched(&test.search("north harbour")[0]),
        ["harbour", "north"]
    );
    assert!(!test.finds("harbour south"));
}

#[test]
fn a_search_is_words_and_never_a_query_language() {
    let test = index_of(&["She said \"wait\" NOT now", "Open src/main.rs", "Don't"]);

    for text in [
        "\"wait\"", "\"wait", "wait\"", "NOT now", "main.rs", "src/main", "don't", "wait -",
        "* now",
    ] {
        assert_eq!(test.search(text).len(), 1, "{text}");
    }

    for text in [
        "",
        " \n",
        "\"",
        "\"\"",
        "*",
        "-",
        "\0",
        "text:wait",
        "wait OR main",
        "NEAR(said now)",
        "^now)",
        "wait\0\"",
    ] {
        test.search(text);
    }

    assert!(!test.finds("wait OR main"));
    assert!(!test.finds("-"));
}

#[test]
fn a_long_search_is_no_error() {
    let text = "harbour ".repeat(2_000);
    let test = index_of(&["The harbour"]);

    assert!(test.finds(&text));
}

#[test]
fn only_chats_of_the_allowed_groups_are_found() {
    let test = TestIndex::new();
    let groups = [None, Some(GroupId::generate()), Some(GroupId::generate())];
    let chats = groups.map(|group| {
        let mut chat = Chat::in_group(group);
        chat.person_says("harbour");
        test.add(&chat);
        chat.id
    });
    let search = |among: Among| {
        let found = test.index.search("harbour", &among, 100).unwrap();
        let mut found: Vec<_> = found.into_iter().map(|it| it.chat).collect();
        found.sort();
        found
    };

    assert_eq!(search(Among::EveryGroup), chats);
    assert_eq!(search(Among::Groups([groups[1]].into())), [chats[1]]);
    assert_eq!(
        search(Among::Groups([None, groups[2]].into())),
        [chats[0], chats[2]]
    );
    assert!(search(Among::Groups([].into())).is_empty());
}

#[test]
fn the_newest_come_first_up_to_the_limit_and_three_of_each_chat() {
    let test = TestIndex::new();
    let mut quiet = Chat::new();
    let once = quiet.person_says("harbour");
    let mut busy = Chat::new();
    let often: Vec<_> = (0..5).map(|_| busy.person_says("harbour")).collect();
    test.add(&quiet);
    test.add(&busy);

    let found = test.search("harbour");
    let entries: Vec<_> = found.iter().map(|it| (it.chat, it.entry)).collect();
    assert_eq!(
        entries,
        [
            (busy.id, often[4]),
            (busy.id, often[3]),
            (busy.id, often[2]),
            (quiet.id, once),
        ]
    );

    let two = test.index.search("harbour", &Among::EveryGroup, 2).unwrap();
    assert_eq!(two, found[..2]);
}

#[test]
fn a_title_is_among_the_three_of_its_chat_however_old_it_is() {
    let test = TestIndex::new();
    let mut chat = Chat::new();
    let titled = chat.update(json!({
        "sessionUpdate": "session_info_update", "title": "The harbour",
    }));
    let often: Vec<_> = (0..4).map(|_| chat.person_says("harbour")).collect();
    test.add(&chat);

    let found = test.search("harbour");

    let entries: Vec<_> = found.iter().map(|it| it.entry).collect();
    assert_eq!(entries, [often[3], often[2], titled]);
}

#[test]
fn an_extract_is_short_and_on_one_line_and_marks_each_match_in_it() {
    let filler = "wörter ".repeat(100);
    let text = format!("{filler}\nthe harbour\nand Harbours {filler}harbour");
    let test = index_of(&[&text]);

    let found = test.search("harbour");

    assert_eq!(matched(&found[0]), ["harbour", "Harbours"]);
    let extract = &found[0].extract.text;
    assert!(extract.chars().count() <= 240);
    assert!(!extract.contains('\n'));
    assert!(extract.starts_with("wörter ") && extract.ends_with(" wörter"));
}

#[test]
fn a_match_longer_than_an_extract_is_cut() {
    let word = "é".repeat(1_000);
    let test = index_of(&[&word]);

    let found = test.search("eee");

    assert_eq!(matched(&found[0]), ["é".repeat(240)]);
}

#[test]
fn control_characters_in_a_message_do_not_look_like_matches() {
    let test = index_of(&["one \u{1}two\u{2} three\0 harbour"]);

    let found = test.search("harbour");

    assert_eq!(matched(&found[0]), ["harbour"]);
    assert_eq!(found[0].extract.text, "one  two  three  harbour");
}

#[test]
fn thoughts_tools_questions_and_files_are_left_out() {
    let test = TestIndex::new();
    let mut chat = Chat::new();
    let secret = json!({ "type": "text", "text": "harbour" });
    chat.update(json!({
        "sessionUpdate": "agent_thought_chunk", "messageId": "t1", "content": secret,
    }));
    chat.update(json!({
        "sessionUpdate": "agent_thought", "messageId": "t1", "content": [secret],
    }));
    chat.update(json!({
        "sessionUpdate": "tool_call_update", "toolCallId": "c1", "title": "harbour",
        "content": [{ "type": "content", "content": secret }], "rawInput": "harbour",
    }));
    chat.update(json!({
        "sessionUpdate": "tool_call_content_chunk", "toolCallId": "c1",
        "content": { "type": "content", "content": secret },
    }));
    chat.update(json!({
        "sessionUpdate": "user_message", "messageId": "u1", "content": [secret],
    }));
    chat.update(json!({
        "sessionUpdate": "agent_message_chunk", "messageId": "m1",
        "content": {
            "type": "resource",
            "resource": { "uri": "file:///harbour", "text": "harbour" },
        },
    }));
    chat.message(
        AcpSide::Agent,
        json!({
            "jsonrpc": "2.0", "id": 1, "method": "elicitation/create",
            "params": { "sessionId": "session-1", "message": "harbour" },
        }),
    );
    chat.message(
        AcpSide::Client,
        json!({ "jsonrpc": "2.0", "id": 1, "result": { "content": { "key": "harbour" } } }),
    );
    test.add(&chat);

    assert!(!test.finds("harbour"));
}
