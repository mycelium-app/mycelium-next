#![cfg(unix)]
#![allow(clippy::unwrap_used)]

mod common;

use std::{
    collections::BTreeMap,
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
};

use common::{is_opencode_apart, program};
use runtime_harness::{
    harness::Harness,
    session_files::{SessionFile, SessionFiles, SessionFilesError},
};
use runtime_protocol::id::SessionId;
use tempfile::TempDir;

const SESSION: &str = "0a1b-22";
const CLAUDE: &str = "projects/-work/0a1b-22.jsonl";
const CODEX: &str = "sessions/2026/05/01/rollout-2026-05-01T10-00-00-0a1b-22.jsonl";

fn session() -> SessionId {
    SessionId::new(SESSION)
}

fn in_home(harness: Harness, home: &Path) -> SessionFiles {
    SessionFiles {
        harness,
        program: None,
        wrapper: Vec::new(),
        port: None,
        login: None,
        environment: BTreeMap::from([("HOME".into(), home.into())]),
    }
}

fn write(home: &Path, name: &str, content: &str) {
    let path = home.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn file(name: &str, content: &str) -> SessionFile {
    SessionFile {
        name: name.to_owned(),
        content: content.into(),
    }
}

async fn read(files: &SessionFiles) -> Option<Vec<SessionFile>> {
    let mut read = files.read(&session(), Path::new("/")).await.unwrap();
    if let Some(files) = &mut read {
        files.sort_by(|a, b| a.name.cmp(&b.name));
    }

    read
}

async fn place(files: &SessionFiles, placed: Vec<SessionFile>) -> Result<(), SessionFilesError> {
    files.place(&session(), Path::new("/"), placed).await
}

#[tokio::test]
async fn only_files_of_the_session_are_read() {
    let home = TempDir::new().unwrap();
    let below = "projects/-work/0a1b-22/subagents/agent-1.jsonl";
    write(home.path(), &format!(".claude/{CLAUDE}"), "mine");
    write(home.path(), &format!(".claude/{below}"), "helper");
    write(home.path(), ".claude/projects/-work/other.jsonl", "other");
    write(home.path(), ".claude/.credentials.json", "secret");
    write(home.path(), &format!(".codex/{CODEX}"), "mine");
    write(
        home.path(),
        ".codex/sessions/2026/05/01/rollout-2026-05-01T10-00-00-other.jsonl",
        "other",
    );
    write(
        home.path(),
        &format!(".codex/{}", CODEX.replace("0a1b", "9-0a1b")),
        "other",
    );
    write(home.path(), ".codex/auth.json", "secret");
    write(
        home.path(),
        ".claude/projects/-closed/0a1b-22.jsonl",
        "closed",
    );
    let closed = home.path().join(".claude/projects/-closed");
    for mode in [0o000, 0o400] {
        fs::set_permissions(&closed, fs::Permissions::from_mode(mode)).unwrap();
        let claude = read(&in_home(Harness::ClaudeCode, home.path())).await;
        assert_eq!(
            claude,
            Some(vec![file(CLAUDE, "mine"), file(below, "helper")])
        );
        let codex = read(&in_home(Harness::Codex, home.path())).await;
        assert_eq!(codex, Some(vec![file(CODEX, "mine")]));
    }

    fs::set_permissions(&closed, fs::Permissions::from_mode(0o700)).unwrap();
}

#[tokio::test]
async fn a_link_an_agent_made_is_not_followed() {
    let home = TempDir::new().unwrap();
    write(home.path(), "secret/key", "secret");
    let folder = home.path().join(".claude/projects/-work/0a1b-22");
    fs::create_dir_all(&folder).unwrap();
    symlink(home.path().join("secret/key"), folder.join("key")).unwrap();
    symlink(home.path().join("secret"), folder.join("folder")).unwrap();
    symlink(
        home.path().join("secret/key"),
        folder.with_extension("jsonl"),
    )
    .unwrap();
    symlink(
        home.path().join("secret"),
        home.path().join(".claude/projects/-away"),
    )
    .unwrap();

    let files = in_home(Harness::ClaudeCode, home.path());
    assert_eq!(read(&files).await, None);
    for name in [
        "projects/-away/0a1b-22.jsonl",
        "projects/-away/0a1b-22/sub/x",
    ] {
        assert!(place(&files, vec![file(name, "mine")]).await.is_err());
    }

    let secret = home.path().join("secret");
    assert_eq!(fs::read_dir(&secret).unwrap().count(), 1);
    place(&files, vec![file(CLAUDE, "mine")]).await.unwrap();
    assert_eq!(read(&files).await, Some(vec![file(CLAUDE, "mine")]));
    assert_eq!(fs::read_to_string(secret.join("key")).unwrap(), "secret");
}

#[tokio::test]
async fn a_link_in_place_of_the_agents_folder_is_not_followed() {
    let home = TempDir::new().unwrap();
    write(home.path(), "secret/tool/0a1b-22/key", "secret");
    fs::create_dir(home.path().join(".claude")).unwrap();
    symlink(
        home.path().join("secret"),
        home.path().join(".claude/projects"),
    )
    .unwrap();

    let files = in_home(Harness::ClaudeCode, home.path());
    assert_eq!(read(&files).await, None);
    assert!(place(&files, vec![file(CLAUDE, "mine")]).await.is_err());
    let secret = home.path().join("secret/tool/0a1b-22/key");
    assert_eq!(fs::read_to_string(secret).unwrap(), "secret");
}

#[tokio::test]
async fn placed_files_replace_what_was_there() {
    let home = TempDir::new().unwrap();
    let stale = CODEX.replace("05/01", "04/30");
    let other = CODEX.replace(SESSION, "other");
    write(home.path(), &format!("elsewhere/{stale}.zst"), "stale");
    write(home.path(), &format!("elsewhere/{CODEX}"), "stale");
    write(home.path(), &format!("elsewhere/{other}"), "other");
    let mut files = in_home(Harness::Codex, home.path());
    let elsewhere = home.path().join("elsewhere");
    files
        .environment
        .insert("CODEX_HOME".into(), elsewhere.clone().into());

    place(&files, vec![file(CODEX, "new")]).await.unwrap();

    assert_eq!(read(&files).await, Some(vec![file(CODEX, "new")]));
    assert_eq!(fs::read_to_string(elsewhere.join(other)).unwrap(), "other");
    let mode = fs::metadata(elsewhere.join(CODEX))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[tokio::test]
async fn a_session_goes_on_with_another_account() {
    let home = TempDir::new().unwrap();
    for (harness, name) in [(Harness::ClaudeCode, CLAUDE), (Harness::Codex, CODEX)] {
        let own = in_home(harness, home.path());
        place(&own, vec![file(name, "mine")]).await.unwrap();
        let login = home.path().join(harness.id());
        let mut account = own.clone();
        account.login = Some(login.clone());
        assert_eq!(read(&account).await, None);

        place(&account, read(&own).await.unwrap()).await.unwrap();
        assert_eq!(fs::read_to_string(login.join(name)).unwrap(), "mine");
        assert_eq!(read(&own).await, Some(vec![file(name, "mine")]));
    }
}

#[tokio::test]
async fn files_below_the_session_are_replaced_with_it() {
    let home = TempDir::new().unwrap();
    let claude = in_home(Harness::ClaudeCode, home.path());
    let below = |name| format!("projects/-work/0a1b-22/{name}");
    let old = vec![
        file(CLAUDE, "old"),
        file(&below("a/x"), "old"),
        file(&below("b"), "old"),
    ];
    place(&claude, old.clone()).await.unwrap();
    assert_eq!(read(&claude).await, Some(old));

    let new = vec![
        file(CLAUDE, "new"),
        file(&below("a"), "one"),
        file(&below("a.new"), "two"),
    ];
    place(&claude, new.clone()).await.unwrap();
    assert_eq!(read(&claude).await, Some(new.clone()));

    let data = home.path().join(".claude");
    fs::remove_file(data.join(CLAUDE)).unwrap();
    assert_eq!(read(&claude).await, None);
    assert!(
        place(&claude, vec![file(&below("b"), "new")])
            .await
            .is_err()
    );
    let main = vec![file(CLAUDE, "newest")];
    place(&claude, main.clone()).await.unwrap();
    assert_eq!(read(&claude).await, Some(main));
    assert_eq!(fs::read_dir(data).unwrap().count(), 1);
}

#[tokio::test]
async fn a_session_that_cannot_be_read_as_a_whole_is_an_error() {
    let home = TempDir::new().unwrap();
    let claude = in_home(Harness::ClaudeCode, home.path());
    write(home.path(), &format!(".claude/{CLAUDE}"), "mine");
    let closed = home.path().join(".claude/projects/-work/0a1b-22/subagents");
    fs::create_dir_all(&closed).unwrap();
    fs::set_permissions(&closed, fs::Permissions::from_mode(0o000)).unwrap();

    let read = claude.read(&session(), Path::new("/")).await;
    fs::set_permissions(&closed, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(matches!(read, Err(SessionFilesError::Io(_))));
}

#[tokio::test]
async fn a_name_from_elsewhere_cannot_reach_another_file() {
    let home = TempDir::new().unwrap();
    let claude = in_home(Harness::ClaudeCode, home.path());
    write(home.path(), &format!(".claude/{CLAUDE}"), "mine");
    for name in [
        "settings.json",
        "projects/-work/other.jsonl",
        "projects/../0a1b-22.jsonl",
        "projects/-work/0a1b-22/../../../settings.json",
        "/projects/-work/0a1b-22.jsonl",
        "projects/./0a1b-22.jsonl",
        "projects//0a1b-22.jsonl",
        "projects/-work/0a1b-22/1/2/3/4/5/6/7/8/9/10/11/12/13/14/x",
        "",
    ] {
        let placed = place(&claude, vec![file(name, "bad")]).await;
        assert!(
            matches!(placed, Err(SessionFilesError::WrongFile(_))),
            "{name}"
        );
    }

    let twice = vec![file(CLAUDE, "one"), file(CLAUDE, "two")];
    for wrong in [Vec::new(), twice] {
        assert!(place(&claude, wrong).await.is_err());
    }

    assert_eq!(read(&claude).await, Some(vec![file(CLAUDE, "mine")]));
    let odd = SessionId::new("../../x");
    assert_eq!(claude.read(&odd, Path::new("/")).await.unwrap(), None);
    assert!(
        claude
            .place(&odd, Path::new("/"), Vec::new())
            .await
            .is_err()
    );
}

/// Remembers what it was asked, and does not replace a session it has.
const OPENCODE: &str = r#"
[ "$1" = --version ] && exec cat version
echo "$* home=$HOME data=$XDG_DATA_HOME" >> asked
echo "$OPENCODE_CONFIG_CONTENT" >> configs
[ -d "$HOME" ] && ls -ld "$HOME" >> homes
session="$XDG_DATA_HOME/session"
case "$*" in
    *delete*)
        [ -e "$XDG_DATA_HOME/locked" ] && echo "database is locked" >&2 && exit 1
        [ -e "$session" ] || { echo "Session not found" >&2; exit 1; }
        rm "$session"
        ;;
    *export*) cat "$session" ;;
    *import*)
        for file; do :; done
        [ -e "$session" ] && echo "Session already exists" >&2 && exit 0
        cp "$file" "$session" && echo "Imported session: 0a1b-22"
        ;;
esac
"#;

#[tokio::test]
async fn both_versions_of_opencode_replace_the_session() {
    for (version, group) in [("1.19.6", ""), ("opencode v2.3.0", "session --standalone ")] {
        let home = TempDir::new().unwrap();
        let folder = home.path().join("work");
        write(&folder, "version", version);
        let old = r#"{ "info": { "id": "0a1b-22" }, "messages": [] }"#;
        let new = r#"{ "info": { "id": "0a1b-22" }, "messages": ["more"] }"#;
        write(home.path(), "data/session", old);
        let mut files = in_home(Harness::OpenCode, home.path());
        files.program = Some(program("pretend_opencode", OPENCODE).to_owned());
        for (name, value) in [
            ("PATH", std::env::var_os("PATH").unwrap()),
            ("XDG_DATA_HOME", home.path().join("data").into()),
            ("OPENCODE_CONFIG_DIR", folder.clone().into()),
        ] {
            files.environment.insert(name.into(), value);
        }

        let name = "0a1b-22.json";
        let read = files.read(&session(), &folder).await.unwrap();
        assert_eq!(read, Some(vec![file(name, old)]));
        let placed = vec![file(name, new)];
        files
            .place(&session(), &folder, placed.clone())
            .await
            .unwrap();
        let read = files.read(&session(), &folder).await.unwrap();
        assert_eq!(read, Some(placed));

        fs::remove_file(home.path().join("data/session")).unwrap();
        files
            .place(&session(), &folder, vec![file(name, new)])
            .await
            .unwrap();
        write(home.path(), "data/locked", "");
        let placed = files
            .place(&session(), &folder, vec![file(name, old)])
            .await;
        assert!(matches!(placed, Err(SessionFilesError::Refused { .. })));

        let other = file(name, r#"{ "info": { "id": "other" } }"#);
        let placed = files.place(&session(), &folder, vec![other]).await;
        assert!(matches!(placed, Err(SessionFilesError::WrongFile(_))));
        let asked = fs::read_to_string(folder.join("asked")).unwrap();
        assert!(
            asked.starts_with(&format!("{group}export 0a1b-22 ")),
            "{asked}"
        );
        assert!(!asked.contains(&format!("home={} ", home.path().display())));
        let configs = fs::read_to_string(folder.join("configs")).unwrap();
        assert!(configs.lines().all(is_opencode_apart), "{configs}");
        let homes = fs::read_to_string(folder.join("homes")).unwrap();
        let is_private = |home: &str| home.starts_with("drwx------");
        assert!(homes.lines().all(is_private), "{homes}");
    }
}

#[tokio::test]
async fn a_sandbox_holds_opencode_while_it_copies() {
    let root = TempDir::new().unwrap();
    let work = root.path().join("work");
    let login = root.path().join("willow");
    write(&work, "version", "1.19.6");
    let mut files = in_home(Harness::OpenCode, root.path());
    let path = std::env::var_os("PATH").unwrap();
    files.environment.insert("PATH".into(), path);
    files.program = Some(program("pretend_opencode", OPENCODE).to_owned());
    files.login = Some(login.clone());
    files.wrapper = vec!["/usr/bin/env".into(), "HOME=/sandbox".into()];

    let content = r#"{ "info": { "id": "0a1b-22" }, "messages": [] }"#;
    let placed = vec![file("0a1b-22.json", content)];
    let place = files.place(&session(), &work, placed.clone()).await;
    place.unwrap();
    let read = files.read(&session(), &work).await.unwrap();
    assert_eq!(read, Some(placed));

    let asked = fs::read_to_string(work.join("asked")).unwrap();
    let own = format!("home=/sandbox data={}", login.display());
    assert!(asked.lines().all(|line| line.ends_with(&own)), "{asked}");
    let import = asked.lines().find(|line| line.starts_with("import"));
    let data = format!("import {}/opencode/", login.display());
    assert!(import.unwrap().starts_with(&data), "{asked}");
}

#[tokio::test]
async fn an_agent_without_copies_starts_again() {
    let home = TempDir::new().unwrap();
    let vibe = in_home(Harness::Vibe, home.path());
    assert_eq!(read(&vibe).await, None);
    assert!(place(&vibe, Vec::new()).await.is_err());
}
