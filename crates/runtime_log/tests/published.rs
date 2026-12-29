#![allow(clippy::unwrap_used)]

mod support;

use std::collections::BTreeMap;

use runtime_protocol::{id::ChatId, log::Status};
use serde_json::Value;
use support::*;

/// A log written by commit 9c031e5, with what it kept as each chat's state.
const PUBLISHED: &str = include_str!("published/step_2.sql");

/// Leaves out open requests, because permission requests no longer count.
fn kept_by_the_published_version(database: &rusqlite::Connection) -> BTreeMap<ChatId, Value> {
    let mut statement = database.prepare("SELECT chat, state FROM chats").unwrap();
    let rows = statement
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .unwrap();
    rows.map(|row| {
        let (chat, state) = row.unwrap();
        let mut state: Value = serde_json::from_str(&state).unwrap();
        state.as_object_mut().unwrap().remove("open_requests");
        (chat.parse().unwrap(), state)
    })
    .collect()
}

#[test]
fn chats_of_the_published_version_open_with_the_same_state() {
    let folder = tempfile::tempdir().unwrap();
    let database = rusqlite::Connection::open(folder.path().join("log.db")).unwrap();
    database.execute_batch(PUBLISHED).unwrap();
    let before = kept_by_the_published_version(&database);
    drop(database);

    let test = TestLog::open(folder);

    let statuses: Vec<Status> = before
        .keys()
        .map(|chat| test.state(*chat).status())
        .collect();
    assert_eq!(statuses, [Status::Failed, Status::Failed, Status::Waiting]);
    for (chat, before) in &before {
        let after = serde_json::to_value(test.state(*chat)).unwrap();
        for (field, value) in before.as_object().unwrap() {
            assert_eq!(&after[field], value, "{field}");
        }

        assert_eq!(test.state(*chat).first_unreadable, None);
    }

    let asking = before.keys().next_back().unwrap();
    let open = test.state(*asking).open_requests;
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].request, 2);
}
