//! Reading the sessions that an agent keeps, with agents that only know the answers.
//! `tests/providers.rs` does it with the real ones.
#![cfg(unix)]
#![allow(clippy::unwrap_used)]

mod common;

use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs,
    os::unix::fs::{PermissionsExt as _, symlink},
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use common::{is_opencode_apart, program};
use runtime_harness::{
    harness::Harness,
    stored_sessions::{StoredSessions, StoredSessionsError, has_sessions, remove_copies},
};
use runtime_protocol::id::{SessionId, Timestamp};
use rusqlite::Connection;
use serde_json::{Value, json};

/// Answers one line for each it reads, from the folder of its sessions, and notes
/// what it saw there and what it was asked. An empty answer is a sign to go on.
const SCRIPT: &str = r#"own="${CLAUDE_CONFIG_DIR:-${CODEX_HOME:-${VIBE_HOME:-$XDG_DATA_HOME/opencode}}}"
seen="$own/../seen"
[ -n "$CLAUDE_CONFIG_DIR" ] && seen="$own/seen"
ls -a "$own" > "$seen" 2>/dev/null
grep -rlF made-up-login "$own" > "$seen-logins" 2>/dev/null
printf "%s" "$OPENCODE_CONFIG_CONTENT" > "$seen-config" 2>/dev/null
exec 3<"$HOME/../../../answers"
while read -r question; do
    printf '%s\n' "$question" >> "$HOME/../../../questions"
    while read -r answer <&3; do
        [ -z "$answer" ] && break
        printf '%s\n' "$answer"
    done
done"#;

struct Machine {
    root: tempfile::TempDir,
}

impl Machine {
    /// `answers` has the lines that follow each question.
    fn new(answers: &[Vec<Value>]) -> Self {
        let root = tempfile::tempdir().unwrap();
        for folder in ["home", "copies"] {
            fs::create_dir(root.path().join(folder)).unwrap();
        }
        let blocks = answers.iter().map(|lines| {
            let lines = lines.iter().map(|line| format!("{line}\n"));
            lines.collect::<String>() + "\n"
        });
        fs::write(root.path().join("answers"), blocks.collect::<String>()).unwrap();
        Self { root }
    }

    fn home(&self) -> PathBuf {
        self.root.path().join("home")
    }

    fn copies(&self) -> PathBuf {
        self.root.path().join("copies")
    }

    fn environment(&self) -> BTreeMap<OsString, OsString> {
        BTreeMap::from([
            ("HOME".into(), self.home().into()),
            ("PATH".into(), std::env::var_os("PATH").unwrap()),
            ("MISTRAL_API_KEY".into(), "made-up".into()),
        ])
    }

    async fn open(&self, harness: Harness) -> Result<StoredSessions, StoredSessionsError> {
        let program = program("agent with sessions", SCRIPT);
        StoredSessions::open(harness, Some(program), &self.environment(), &self.copies()).await
    }

    fn questions(&self) -> Vec<Value> {
        let questions = fs::read_to_string(self.root.path().join("questions")).unwrap();
        let read = |line| serde_json::from_str(line).unwrap();
        questions.lines().map(read).collect()
    }
}

fn answer(method: &str, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": method, "result": result })
}

fn listed(id: &str, folder: &str) -> Value {
    json!({
        "sessionId": id, "cwd": folder, "title": "Plan the garden",
        "updatedAt": "2026-12-01T08:00:00Z",
    })
}

fn update(session: &str, update: Value) -> Value {
    json!({
        "jsonrpc": "2.0", "method": "session/update",
        "params": { "sessionId": session, "update": update },
    })
}

fn said(kind: &str, text: &str) -> Value {
    json!({ "sessionUpdate": kind, "content": { "type": "text", "text": text } })
}

/// Vibe keeps its plugins in folders that nobody may change.
fn write_as_vibe(folder: &Path) {
    let plugin = folder.join("plugins/one");
    fs::create_dir_all(&plugin).unwrap();
    fs::write(plugin.join("plugin.json"), "{}").unwrap();
    fs::set_permissions(plugin, fs::Permissions::from_mode(0o500)).unwrap();
}

fn is_empty(folder: &Path) -> bool {
    fs::read_dir(folder).unwrap().count() == 0
}

#[tokio::test]
async fn every_page_is_listed_and_a_session_is_read_without_its_subagents() {
    let first = json!({ "sessions": [listed("one", "/work/garden")], "nextCursor": "next" });
    let second = json!({ "sessions": [listed("two", "/work/shed")] });
    let machine = Machine::new(&[
        vec![answer("initialize", json!({}))],
        vec![answer("session/list", first)],
        vec![answer("session/list", second)],
        vec![
            update("one", said("user_message_chunk", "Hello")),
            update("child", said("agent_message_chunk", "Hidden")),
            update("one", said("agent_message_chunk", "Welcome")),
            answer("_session/read", json!({})),
        ],
    ]);
    fs::create_dir_all(machine.home().join(".claude/projects")).unwrap();

    assert!(has_sessions(Harness::ClaudeCode, &machine.environment()));
    let mut sessions = machine.open(Harness::ClaudeCode).await.unwrap();

    let found = sessions.sessions();
    let ids: Vec<&str> = found.iter().map(|it| it.id.as_str()).collect();
    assert_eq!(ids, ["one", "two"]);
    assert_eq!(found[0].folder, "/work/garden");
    assert_eq!(found[0].title, "Plan the garden");
    assert_eq!(found[0].updated_at, Some(Timestamp(1_796_112_000_000)));
    let updates = sessions.read(&SessionId::new("one")).await.unwrap();
    let texts: Vec<_> = updates.iter().map(|it| &it["content"]["text"]).collect();
    assert_eq!(texts, ["Hello", "Welcome"]);
    let questions = machine.questions();
    assert_eq!(questions[2]["params"]["cursor"], "next");
    let methods: Vec<_> = questions.iter().map(|it| &it["method"]).collect();
    let wanted = [
        "initialize",
        "session/list",
        "session/list",
        "_session/read",
    ];
    assert_eq!(methods, wanted);
}

#[tokio::test]
async fn vibe_gets_a_private_copy_without_its_login_that_goes_away() {
    let machine = Machine::new(&[
        vec![answer("initialize", json!({ "protocolVersion": 1 }))],
        vec![answer(
            "session/list",
            json!({ "sessions": [listed("one", "/work")] }),
        )],
    ]);
    let own = machine.home().join(".vibe");
    fs::create_dir_all(own.join("logs/session/one")).unwrap();
    let messages = own.join("logs/session/one/messages.jsonl");
    fs::write(&messages, "{}").unwrap();
    let last_year = SystemTime::UNIX_EPOCH + Duration::from_secs(1_750_000_000);
    let file = fs::File::options().write(true).open(messages).unwrap();
    file.set_modified(last_year).unwrap();
    fs::write(own.join(".env"), "MISTRAL_API_KEY=made-up").unwrap();

    let sessions = machine.open(Harness::Vibe).await.unwrap();

    let copy = fs::read_dir(machine.copies()).unwrap().next().unwrap();
    let copy = copy.unwrap().path();
    assert_eq!(copy.metadata().unwrap().permissions().mode() & 0o777, 0o700);
    let seen = fs::read_to_string(copy.join("seen")).unwrap();
    let seen: Vec<&str> = seen.lines().collect();
    assert_eq!(seen, [".", "..", "config.toml", "logs"]);
    let copied = copy.join("copy/logs/session/one/messages.jsonl");
    assert_eq!(fs::read_to_string(&copied).unwrap(), "{}");
    let changed_at = copied.metadata().unwrap().modified().unwrap();
    assert_eq!(changed_at, last_year);
    write_as_vibe(&copy.join("copy/logs/session"));
    drop(sessions);
    assert!(is_empty(&machine.copies()));
}

#[test]
fn copies_that_were_left_behind_are_removed_without_following_links() {
    let folder = tempfile::tempdir().unwrap();
    let (copies, own) = (folder.path().join("copies"), folder.path().join("own"));
    for folder in [&copies, &own] {
        fs::create_dir(folder).unwrap();
    }

    fs::set_permissions(&own, fs::Permissions::from_mode(0o500)).unwrap();
    symlink(&own, copies.join("link")).unwrap();
    write_as_vibe(&copies.join("sessions-one"));

    remove_copies(&copies).unwrap();
    remove_copies(&copies).unwrap();

    assert!(!copies.exists());
    let mode = own.metadata().unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o500);
}

#[tokio::test]
async fn chats_of_an_opencode_that_cannot_be_read_are_not_shown_as_none() {
    let machine = Machine::new(&[
        vec![answer("initialize", json!({ "protocolVersion": 1 }))],
        vec![answer("session/list", json!({ "sessions": [] }))],
    ]);
    let own = machine.home().join(".local/share/opencode");
    fs::create_dir_all(&own).unwrap();
    let database = Connection::open(own.join("opencode.db")).unwrap();
    database
        .execute_batch("create table session (id text); insert into session values ('one');")
        .unwrap();
    drop(database);

    let opened = machine.open(Harness::OpenCode).await;

    assert!(matches!(opened, Err(StoredSessionsError::OtherVersion(_))));
    assert!(is_empty(&machine.copies()));
}

#[tokio::test]
async fn opencode_starts_in_its_copy_without_a_login_and_apart_from_other_chats() {
    let machine = Machine::new(&[
        vec![answer("initialize", json!({ "protocolVersion": 1 }))],
        vec![answer(
            "session/list",
            json!({ "sessions": [listed("one", "/work")] }),
        )],
    ]);
    let own = machine.home().join(".local/share/opencode");
    fs::create_dir_all(&own).unwrap();
    let in_use = Connection::open(own.join("opencode-nightly.db")).unwrap();
    in_use
        .execute_batch(
            "pragma journal_mode = wal;
             create table session_v2 (id text, directory text);
             insert into session_v2 values ('one', '/work');
             create table credential (id text, value text);
             insert into credential values ('key', 'made-up-login');
             create table account (id text, access_token text);
             insert into account values ('sam', 'made-up-login');",
        )
        .unwrap();
    let files = ["opencode-nightly.db", "opencode-nightly.db-wal"].map(|name| own.join(name));
    let before = files.each_ref().map(|file| fs::read(file).unwrap());
    assert!(has_sessions(Harness::OpenCode, &machine.environment()));

    let sessions = machine.open(Harness::OpenCode).await.unwrap();

    assert_eq!(sessions.sessions().len(), 1);
    let copy = fs::read_dir(machine.copies()).unwrap().next().unwrap();
    let copy = copy.unwrap().path().join("copy");
    let with_login = copy.join("seen-logins");
    assert_eq!(fs::read_to_string(with_login).unwrap(), "");
    let config = fs::read_to_string(copy.join("seen-config")).unwrap();
    assert!(is_opencode_apart(&config), "{config}");
    assert_eq!(files.map(|file| fs::read(file).unwrap()), before);
}

#[tokio::test]
async fn sessions_that_codex_does_not_list_are_not_shown_as_none() {
    let machine = Machine::new(&[
        vec![answer("initialize", json!({}))],
        vec![answer("session/list", json!({ "sessions": [] }))],
    ]);
    let own = machine.home().join(".codex/sessions/2026");
    fs::create_dir_all(&own).unwrap();
    fs::write(own.join("rollout-one.jsonl"), "{}").unwrap();

    let opened = machine.open(Harness::Codex).await;

    assert!(matches!(opened, Err(StoredSessionsError::OtherVersion(_))));
    assert!(is_empty(&machine.copies()));
}

#[tokio::test]
async fn sessions_are_not_listed_in_part_while_codex_still_searches() {
    let list = json!({ "sessions": [listed("one", "/work")] });
    let machine = Machine::new(&[
        vec![answer("initialize", json!({}))],
        vec![answer("session/list", list)],
    ]);
    let own = machine.home().join(".codex");
    fs::create_dir_all(own.join("sessions/2026")).unwrap();
    fs::write(own.join("sessions/2026/rollout-one.jsonl"), "{}").unwrap();
    let database = Connection::open(own.join("state_5.sqlite")).unwrap();
    database
        .execute_batch(
            "create table threads (id text, rollout_path text, model_provider text);
             create table backfill_state (id integer, status text);
             insert into backfill_state values (1, 'running');",
        )
        .unwrap();

    let opened = machine.open(Harness::Codex).await;

    assert!(matches!(opened, Err(StoredSessionsError::TooSlow(_))));
    assert!(is_empty(&machine.copies()));
    let query = "select status from backfill_state";
    let status = database.query_row(query, [], |row| row.get::<_, String>(0));
    assert_eq!(status.unwrap(), "running");
}

#[tokio::test]
async fn a_session_with_an_odd_time_or_folder_is_still_listed() {
    let odd = json!({
        "sessionId": "one", "cwd": null, "title": null, "updatedAt": "yesterday",
    });
    let list = json!({ "sessions": [odd, listed("two", "/work")] });
    let machine = Machine::new(&[
        vec![answer("initialize", json!({}))],
        vec![answer("session/list", list)],
    ]);
    fs::create_dir_all(machine.home().join(".claude/projects")).unwrap();

    let sessions = machine.open(Harness::ClaudeCode).await.unwrap();

    let [odd, other] = sessions.sessions() else {
        panic!("expected two sessions");
    };
    assert_eq!((odd.folder.as_str(), odd.updated_at), ("", None));
    assert_eq!(other.folder, "/work");
}

#[tokio::test]
async fn sessions_that_do_not_fit_on_the_disk_are_not_copied() {
    let machine = Machine::new(&[]);
    let own = machine.home().join(".vibe/logs/session");
    fs::create_dir_all(&own).unwrap();
    let huge = fs::File::create(own.join("messages.jsonl")).unwrap();
    huge.set_len(1 << 42).unwrap();

    let error = machine.open(Harness::Vibe).await.err().unwrap();

    assert!(error.to_string().contains("needs 4399.0 GB"), "{error}");
    assert!(is_empty(&machine.copies()));
}

#[tokio::test]
async fn an_agent_that_refuses_says_why_and_leaves_no_copy() {
    let refusal = json!({
        "jsonrpc": "2.0", "id": "session/list",
        "error": { "code": -32603, "message": "The list is broken" },
    });
    let machine = Machine::new(&[
        vec![answer("initialize", json!({ "protocolVersion": 1 }))],
        vec![refusal],
    ]);
    fs::create_dir_all(machine.home().join(".vibe/logs/session")).unwrap();

    let error = machine.open(Harness::Vibe).await.err().unwrap();

    assert!(error.to_string().contains("The list is broken"), "{error}");
    assert!(is_empty(&machine.copies()));
}

#[test]
fn an_agent_without_sessions_is_not_offered() {
    let machine = Machine::new(&[]);

    for harness in Harness::ALL {
        assert!(!has_sessions(harness, &machine.environment()));
    }
}
