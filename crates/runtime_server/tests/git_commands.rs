#![allow(clippy::unwrap_used)]

#[path = "../../runtime_proxy/tests/git/internet.rs"]
#[allow(dead_code)]
mod internet;
mod server;

use std::{
    collections::BTreeMap,
    env, fs,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    process::Command as Program,
};

use runtime_protocol::{
    command::{Command, Reply, StartChat},
    git::{self, Action, ActionFilter, GitRules, PushRule, RecordedAction},
    id::{AccountId, ChatId, GitToolId, HarnessId, Mark, ModelId, RouteId},
    log::{AcpSide, Event},
    mcp::{CallPages, GroupFilter, Outcome},
    settings::{Account, AccountKind, Role, Route, RouteChoice, RouteStep, Rule, SettingId},
};
use serde_json::{Value, json};
use tokio::runtime::Runtime;

use crate::{
    internet::{ADDRESS, Internet, SSH, TOKEN, basic},
    server::{
        Client, Folders, Server, Transcript,
        agent::agent,
        git::{save, set_token, start_with, tool},
        network::{
            WITHIN, answer, change, create_network, finished_turns, git as run_git, join, no_group,
            prompt, wait_until,
        },
        policy::{free_throwaway_chats, isolated, limit_throwaway_chats},
    },
};

const HARBOUR: &str = "studio/harbour";

/// Does with Git what the prompt says, and says "ok;" or what Git printed.
fn works_with_git() -> String {
    let work = r#"answer '"messageId":"m1"'
      state '"running"'
      try() {
        if "$@" > said 2>&1; then say "ok;"; else say "$(/usr/bin/tr -d '"\\\n' < said);"; fi
      }
      git() { /usr/bin/git -c user.name=Sam -c user.email=sam@example.com "$@"; }
      case ${line##*'"text":"'} in
        fetch*) try git pull -q --ff-only ;;
        ssh*) try git ls-remote SSHstudio/harbour.git ;;
        push*)
          echo more >> notes
          git commit -qam more
          try git push -q origin HEAD:refs/heads/topic ;;
        delete*) try git push -q origin :refs/heads/main ;;
        secrets*)
          case "$(/usr/bin/env; /bin/cat .git/config)" in
            *TOKEN*) say "leaked;" ;;
            *'url = ADDRESS/studio/harbour'*) say "clean;" ;;
            *) say "another address;" ;;
          esac ;;
      esac
      state '"idle","stopReason":"end_turn"'"#;
    let work = work.replace("TOKEN", TOKEN).replace("ADDRESS", ADDRESS);
    agent(&work.replace("SSH", SSH))
}

/// Folders whose proxy reaches the pretend internet.
fn with_internet(internet: &Internet) -> Folders {
    let mut folders = Folders::with_proxy();
    let script = format!(
        "#!/bin/sh\nunset no_proxy NO_PROXY\nexport HTTPS_PROXY=http://127.0.0.1:{} SSL_CERT_FILE='{}'\nexec '{}' \"$@\"\n",
        internet.port,
        internet.folder.path().join("authority.pem").display(),
        folders.proxy().display(),
    );
    folders.install("runtime_proxy", &script);
    folders.set_proxy(folders.home().join("bin/runtime_proxy"));
    folders
}

/// The repository has one commit on `main`.
fn start_internet(runtime: &Runtime) -> Internet {
    let internet = runtime.block_on(Internet::start());
    commit_notes(&internet, "first\n");
    internet
}

/// Somebody else pushes this to `main`.
fn commit_notes(internet: &Internet, notes: &str) {
    let folder = tempfile::tempdir().unwrap();
    let to = internet.repository(HARBOUR);
    run_git(folder.path(), &["clone", "-q", to.to_str().unwrap(), "."]);
    fs::write(folder.path().join("notes"), notes).unwrap();
    run_git(folder.path(), &["add", "notes"]);
    run_git(folder.path(), &["commit", "-qm", "notes"]);
    run_git(folder.path(), &["push", "-q", "origin", "HEAD:main"]);
}

fn add_tool(client: &mut Client, rules: GitRules) -> GitToolId {
    let id = GitToolId::generate();
    set_token(client, id, TOKEN).unwrap();
    let tool = git::GitTool {
        ssh_addresses: [SSH.to_owned()].into(),
        no_group_rules: rules,
        ..tool(ADDRESS)
    };
    save(client, [(id, tool)]).unwrap();
    id
}

fn start_chat(client: &mut Client, tool: GitToolId) -> ChatId {
    let start = start_with(&format!("{ADDRESS}/{HARBOUR}.git"), tool);
    let chat = start.chat;
    let started = || client.ask(Command::StartChat(start.clone()));
    wait_until(started, Result::is_ok).unwrap();
    chat
}

/// The questions that a person has not answered yet.
fn open_questions(transcript: &Transcript) -> Vec<(Mark, Value)> {
    let mut open = BTreeMap::new();
    for entry in transcript.entries() {
        let Some(Event::AcpMessage(acp)) = entry.read().unwrap() else {
            continue;
        };
        let message: Value = acp.message.read().unwrap();
        let id = message["id"].to_string();
        match acp.from {
            AcpSide::Runtime if message.get("method").is_some() => {
                open.insert(id, (entry.mark(), message));
            }
            _ => {
                open.remove(&id);
            }
        }
    }

    open.into_values().collect()
}

/// Gives this answer to the next question, and returns the question.
fn answer_next(client: &mut Client, chat: ChatId, option: &str) -> String {
    let asked = client.follow_until(chat, |it| !open_questions(it).is_empty());
    let (request, question) = open_questions(&asked).remove(0);
    answer(client, chat, request, option);
    question.to_string()
}

fn actions(client: &mut Client, chat: ChatId) -> Vec<RecordedAction> {
    let filter = ActionFilter {
        group: GroupFilter::Any,
        worker: None,
        chat: Some(chat),
        tool: None,
        limit: 100,
        pages: CallPages::Network(None),
    };
    let asked = Command::Git(git::Request::ListActions(filter));
    match client.ask(asked).unwrap() {
        Reply::Git(git::Reply::Actions { actions, .. }) => actions,
        reply => panic!("expected actions, got {reply:?}"),
    }
}

fn says(client: &mut Client, chat: ChatId, work: &str, turns: usize, expected: &str) {
    prompt(client, chat, work);
    let spoken = finished_turns(client, chat, turns).spoken();
    assert!(spoken.ends_with(expected), "{work}: {spoken}");
}

fn contents(folders: &Folders, chat: ChatId, file: impl AsRef<Path>) -> String {
    let folder = folders.data().join("folders").join(chat.to_string());
    fs::read_to_string(folder.join(file)).unwrap()
}

#[test]
fn a_chat_without_internet_works_with_a_repository_whose_login_another_machine_has() {
    let runtime = Runtime::new().unwrap();
    let internet = start_internet(&runtime);
    let at_atlas = with_internet(&internet);
    let at_orion = Folders::with_proxy().with_sandbox();
    at_orion.install("acp_mock", &works_with_git());
    let [atlas, orion] = [&at_atlas, &at_orion].map(Server::start);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    create_network(&mut on_atlas, "atlas");
    join(&mut on_atlas, &mut on_orion, "orion", Role::Worker);
    limit_throwaway_chats(&mut on_atlas, &isolated());
    let rules = GitRules {
        fetch: Rule::Allow,
        push: PushRule::AskOnceForBranch,
        delete: Rule::Deny,
    };
    let tool = add_tool(&mut on_atlas, rules);

    let chat = start_chat(&mut on_orion, tool);
    says(&mut on_orion, chat, "ssh", 1, "ok;");
    assert_eq!(contents(&at_orion, chat, "notes"), "first\n");
    commit_notes(&internet, "second\n");
    says(&mut on_orion, chat, "fetch", 2, "ok;ok;");
    assert_eq!(contents(&at_orion, chat, "notes"), "second\n");
    prompt(&mut on_orion, chat, "push");
    let question = answer_next(&mut on_orion, chat, "allow_once");
    for part in [HARBOUR, "Branches: topic"] {
        assert!(question.contains(part), "{question}");
    }

    finished_turns(&mut on_orion, chat, 3);
    says(&mut on_orion, chat, "push", 4, "ok;ok;ok;ok;");
    prompt(&mut on_orion, chat, "delete");
    let refused = finished_turns(&mut on_orion, chat, 5).spoken();
    assert!(refused.contains("may not delete branches"), "{refused}");
    says(&mut on_orion, chat, "secrets", 6, "clean;");

    let settings = at_orion.data().join("git").join(chat.to_string());
    let openssl = ["x509", "-noout", "-hash", "-in", "c91a3518.0"];
    let mut openssl = Program::new("openssl")
        .args(openssl)
        .current_dir(settings.join("agent"))
        .output()
        .unwrap();
    openssl.stdout.truncate(8);
    assert_eq!(openssl.stdout, b"c91a3518");

    let sandbox = at_orion.runtime().join("sandbox").join(chat.to_string());
    let told = fs::read(sandbox.join("settings.json")).unwrap();
    let told: Value = serde_json::from_slice(&told).unwrap();
    let certificate = settings.join("agent/c91a3518.0");
    assert_eq!(told["harness"]["git_certificates"], json!([certificate]));

    let refs = runtime.block_on(internet.refs(HARBOUR));
    assert_eq!(refs, ["refs/heads/main", "refs/heads/topic"]);
    let done = actions(&mut on_atlas, chat).into_iter();
    let done: Vec<_> = done.map(|it| (it.action, it.outcome)).collect();
    let expected = [
        (Action::Delete, Outcome::Denied),
        (Action::Push, Outcome::Succeeded),
        (Action::Push, Outcome::Succeeded),
        (Action::Fetch, Outcome::Succeeded),
        (Action::Clone, Outcome::Succeeded),
    ];
    assert_eq!(done, expected);
}

#[test]
fn a_person_who_starts_a_chat_with_a_repository_is_asked_only_for_what_its_agent_does() {
    let runtime = Runtime::new().unwrap();
    let internet = start_internet(&runtime);
    let mut folders = with_internet(&internet);
    folders.go_past_proxies_to("git.example.com");
    folders.install("acp_mock", &works_with_git());
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    free_throwaway_chats(&mut client);
    let rules = GitRules {
        fetch: Rule::Ask,
        ..GitRules::DENY
    };
    let tool = add_tool(&mut client, rules);
    let chat = start_chat(&mut client, tool);

    says(&mut client, chat, "secrets", 1, "clean;");
    prompt(&mut client, chat, "fetch");
    let question = answer_next(&mut client, chat, "reject");
    assert!(question.contains("may this chat read"), "{question}");
    let refused = finished_turns(&mut client, chat, 2).spoken();
    assert!(refused.contains("A person did not allow this"), "{refused}");

    let done = actions(&mut client, chat).into_iter();
    let done: Vec<_> = done.map(|it| (it.action, it.asked, it.outcome)).collect();
    let expected = [
        (Action::Fetch, true, Outcome::Rejected),
        (Action::Clone, true, Outcome::Succeeded),
    ];
    assert_eq!(done, expected);
}

/// A file of Git LFS that is on the server: what it holds, and its ID.
const WAVES: (&str, &str) = (
    "the sound of waves\n",
    "00f03f9d0ac0ea506187cf4054f1c15862061c54805c2148f8203ce5a5348c9a",
);

const CODEX_LOGIN: &str = r#"{"tokens":{"id_token":"made-up-id","access_token":"made-up-access","refresh_token":"made-up-refresh","account_id":"made-up-account"},"last_refresh":"2099-01-01T09:00:00Z"}"#;

/// The folder of the program `git-lfs`.
fn git_lfs() -> Option<PathBuf> {
    let path = env::var_os("PATH").unwrap();
    let found = env::split_paths(&path).find(|folder| folder.join("git-lfs").is_file());
    if found.is_none() {
        eprintln!("Skipped: git-lfs is not on the path");
    }

    found
}

/// Works with files of Git LFS as the prompt says. `looks` finds what holds the login,
/// also after Git LFS has told all that it sends and gets. It has to find the file
/// `planted`.
fn works_with_files(git_lfs: &Path) -> String {
    let work = r#"answer '"messageId":"m1"'
      state '"running"'
      PATH=$PATH:/usr/bin:/bin:GIT_LFS
      try() {
        if "$@" > said 2>&1; then say "ok;"; else say "$(tr -d '"\\\n\t' < said);"; fi
      }
      push() {
        echo "$1" > "$1.wav"
        git add "$1.wav"
        git -c user.name=Sam -c user.email=sam@example.com commit -qm "$1"
        try git push -q origin "HEAD:refs/heads/$1"
      }
      case ${line##*'"text":"'} in
        pull*)
          [ -n "$GIT_SSL_CAINFO" ] && say "named;"
          git lfs install --local > said 2>&1
          try git lfs pull
          say "$(cat waves.wav);" ;;
        storm*) push storm ;;
        rain*) push rain ;;
        looks*)
          rm -r .git/lfs/objects
          GIT_TRACE=1 GIT_CURL_VERBOSE=1 git lfs fetch > traced 2>&1
          grep -q gitlab-lfs/objects traced && say "traced;"
          env > environment
          settings=$(dirname "$GIT_CONFIG_VALUE_0")
          for secret in SECRETS; do
            echo "$secret" | tr -d '|' > planted
            grep -rlsF -f planted . "$HOME" "$settings" /tmp > found
            say "$(tr '\n' ' ' < found);"
          done ;;
      esac
      state '"idle","stopReason":"end_turn"'"#;
    let encoded = basic().replace("Basic ", "");
    let secrets = [TOKEN, &encoded].map(|secret| {
        let (start, end) = secret.split_at(8);
        format!("'{start}|{end}'")
    });
    let work = work.replace("GIT_LFS", git_lfs.to_str().unwrap());
    agent(&work.replace("SECRETS", &secrets.join(" ")))
}

/// Puts a file of Git LFS into the repository, and what it holds on the server.
fn commit_waves(internet: &Internet) {
    let (waves, id) = WAVES;
    let files = internet.folder.path().join("files");
    fs::create_dir(&files).unwrap();
    fs::write(files.join(id), waves).unwrap();
    let folder = tempfile::tempdir().unwrap();
    let to = internet.repository(HARBOUR);
    run_git(folder.path(), &["clone", "-q", to.to_str().unwrap(), "."]);
    let attributes = "*.wav filter=lfs diff=lfs merge=lfs -text\n";
    fs::write(folder.path().join(".gitattributes"), attributes).unwrap();
    let pointer = format!(
        "version https://git-lfs.github.com/spec/v1\noid sha256:{id}\nsize {}\n",
        waves.len()
    );
    fs::write(folder.path().join("waves.wav"), pointer).unwrap();
    run_git(folder.path(), &["add", "."]);
    run_git(folder.path(), &["commit", "-qm", "waves"]);
    run_git(folder.path(), &["push", "-q", "origin", "HEAD:main"]);
}

/// Has No Group use a Codex account whose login stays outside the sandbox.
fn use_hidden_login(client: &mut Client, folders: &Folders) {
    let account = AccountId::generate();
    let harness = HarnessId::new("codex");
    let settings = Account {
        name: "Everyday".to_owned(),
        kind: AccountKind::Subscription {
            harness: harness.clone(),
        },
        monthly_limit: None,
    };
    change(client, SettingId::Account(account), &settings).unwrap();
    let id = RouteId::generate();
    let route = Route {
        name: "Everyday".to_owned(),
        steps: vec![RouteStep {
            choices: vec![RouteChoice {
                harness,
                model: ModelId::new("large"),
                account,
                effort: None,
            }],
        }],
    };
    change(client, SettingId::Route(id), &route).unwrap();
    let mut group = no_group(client);
    group.routes.insert(id);
    group.default_route = Some(id);
    change(client, SettingId::Group(None), &group).unwrap();
    let login = folders.data().join("logins");
    let login = login.join(format!("{account}-hidden-sandboxed"));
    let mut private = fs::DirBuilder::new();
    private.recursive(true).mode(0o700).create(&login).unwrap();
    fs::write(login.join("auth.json"), CODEX_LOGIN).unwrap();
    client.ask(Command::ListHarnesses).unwrap();
}

fn a_chat_works_with_files_of_git_lfs(has_hidden_login: bool) {
    let Some(git_lfs) = git_lfs() else {
        return;
    };
    let runtime = Runtime::new().unwrap();
    let internet = start_internet(&runtime);
    commit_waves(&internet);
    let folders = with_internet(&internet).with_sandbox();
    let harness = if has_hidden_login {
        "codex-acp"
    } else {
        "acp_mock"
    };
    folders.install(harness, &works_with_files(&git_lfs));
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    limit_throwaway_chats(&mut client, &isolated());
    let rules = GitRules {
        fetch: Rule::Allow,
        push: PushRule::AskOnceForBranch,
        delete: Rule::Deny,
    };
    let tool = add_tool(&mut client, rules);
    let mut start = start_with(&format!("{ADDRESS}/{HARBOUR}.git"), tool);
    if has_hidden_login {
        use_hidden_login(&mut client, &folders);
        start = StartChat {
            agent: None,
            ..start
        };
    }

    let chat = start.chat;
    client.ask(Command::StartChat(start)).unwrap();

    let named = if has_hidden_login { "named;" } else { "" };
    let pulled = format!("{named}ok;{};", WAVES.0.trim_end());
    prompt(&mut client, chat, "pull");
    assert_eq!(finished_turns(&mut client, chat, 1).spoken(), pulled);

    prompt(&mut client, chat, "storm");
    let question = answer_next(&mut client, chat, "allow_once");
    assert!(
        question.contains("may this chat upload files"),
        "{question}"
    );
    let pushed = finished_turns(&mut client, chat, 2).spoken();
    assert_eq!(pushed, format!("{pulled}ok;"));

    let on_server = || {
        let files = fs::read_dir(internet.folder.path().join("files")).unwrap();
        let mut files: Vec<_> = files
            .map(|file| fs::read_to_string(file.unwrap().path()).unwrap())
            .collect();
        files.sort();
        files
    };
    assert_eq!(on_server(), ["storm\n", WAVES.0]);

    prompt(&mut client, chat, "rain");
    answer_next(&mut client, chat, "reject");
    let refused = finished_turns(&mut client, chat, 3).spoken();
    assert!(refused.contains("A person did not allow this"), "{refused}");
    assert_eq!(on_server(), ["storm\n", WAVES.0]);
    let refs = runtime.block_on(internet.refs(HARBOUR));
    assert_eq!(refs, ["refs/heads/main", "refs/heads/storm"]);

    says(
        &mut client,
        chat,
        "looks",
        4,
        "traced;./planted ;./planted ;",
    );
}

#[test]
fn a_chat_in_a_sandbox_works_with_files_of_git_lfs() {
    a_chat_works_with_files_of_git_lfs(false);
}

#[test]
fn a_chat_in_a_sandbox_whose_login_is_hidden_works_with_files_of_git_lfs() {
    a_chat_works_with_files_of_git_lfs(true);
}
