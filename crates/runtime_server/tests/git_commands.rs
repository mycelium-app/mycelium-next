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
    git::{
        self, Action, ActionFilter, GitRules, GitToolNames, PushRule, RecordedAction, ToolState,
    },
    id::{AccountId, ChatId, GitToolId, GroupId, HarnessId, Mark, ModelId, RouteId},
    log::{AcpSide, ChatFolder, Event},
    mcp::{CallPages, GroupFilter, Outcome},
    settings::{
        Account, AccountKind, Environment, Group, Internet as Sites, Policy, Role, Route,
        RouteChoice, RouteStep, Rule, SettingId,
    },
};
use serde_json::{Value, json};
use tokio::runtime::Runtime;

use crate::{
    internet::{ADDRESS, Internet, SSH, TOKEN, basic, basic_of},
    server::{
        Client, Folders, Server, Transcript,
        agent::agent,
        git::{clone_failures, name_tool, names_id, save, set_token, start_with, tool},
        network::{
            WITHIN, answer, change, create_network, finished_turns, git as run_git, join, no_group,
            prompt, route, settings, start_in, wait_until,
        },
        policy::{free_throwaway_chats, isolated, limit_throwaway_chats},
    },
};

const HARBOUR: &str = "studio/harbour";
/// Everyone can read it.
const OPEN: &str = "studio/open";

/// Does with Git what the prompt says, and says "ok;" or what Git printed.
fn works_with_git() -> String {
    let work = r#"answer '"messageId":"m1"'
      state '"running"'
      try() {
        if "$@" > said 2>&1; then say "ok;"; else say "$(/usr/bin/tr -d '"\\\n' < said);"; fi
      }
      git() { /usr/bin/git -c user.name=Sam -c user.email=sam@example.com "$@"; }
      case ${line##*'"text":"'} in
        clone*) /usr/bin/rm -rf harbour; try git clone -q ADDRESS/studio/harbour.git harbour ;;
        fetch*) try git pull -q --ff-only ;;
        ssh*) try git ls-remote SSHstudio/harbour.git ;;
        other*) try git ls-remote https://github.com/studio/harbour.git ;;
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
    commit_notes(&internet, HARBOUR, "first\n");
    internet
}

/// Somebody else pushes this to `main`.
fn commit_notes(internet: &Internet, repository: &str, notes: &str) {
    let folder = tempfile::tempdir().unwrap();
    let to = internet.repository(repository);
    run_git(folder.path(), &["clone", "-q", to.to_str().unwrap(), "."]);
    fs::write(folder.path().join("notes"), notes).unwrap();
    run_git(folder.path(), &["add", "notes"]);
    run_git(folder.path(), &["commit", "-qm", "notes"]);
    run_git(folder.path(), &["push", "-q", "origin", "HEAD:main"]);
}

fn add_tool(client: &mut Client, rules: GitRules) -> GitToolId {
    let id = add_tool_without_token(client, rules);
    set_token(client, id, TOKEN).unwrap();
    id
}

fn add_tool_without_token(client: &mut Client, rules: GitRules) -> GitToolId {
    let id = GitToolId::generate();
    let tool = git::GitTool {
        ssh_addresses: [SSH.to_owned()].into(),
        no_group_rules: rules,
        ..tool(ADDRESS)
    };
    save(client, [(id, tool)]).unwrap();
    id
}

fn start_chat(client: &mut Client, tool: GitToolId, repository: &str) -> ChatId {
    let start = start_with(&format!("{ADDRESS}/{repository}.git"), tool);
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

fn why_not_cloned(client: &mut Client, chat: ChatId) -> String {
    let failed = client.follow_until(chat, |it| !clone_failures(&it.events()).is_empty());
    clone_failures(&failed.events()).remove(0)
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
    name_tool(&mut on_atlas, tool, "Willow GitLab").unwrap();
    wait_until(
        || settings(&mut on_orion),
        |told| told.iter().any(|(id, _)| *id == names_id()),
    );

    let chat = start_chat(&mut on_orion, tool, HARBOUR);
    says(&mut on_orion, chat, "ssh", 1, "ok;");
    assert_eq!(contents(&at_orion, chat, "notes"), "first\n");
    commit_notes(&internet, HARBOUR, "second\n");
    says(&mut on_orion, chat, "fetch", 2, "ok;ok;");
    assert_eq!(contents(&at_orion, chat, "notes"), "second\n");
    prompt(&mut on_orion, chat, "push");
    let question = answer_next(&mut on_orion, chat, "allow_once");
    let title = format!("push to {HARBOUR} at Willow GitLab?");
    for part in [title.as_str(), "Branches: topic"] {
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
    let done = actions(&mut on_atlas, chat);
    assert!(done.iter().all(|it| it.tool_name == "Willow GitLab"));
    let done = done.into_iter();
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
    let chat = start_chat(&mut client, tool, HARBOUR);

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

#[test]
fn a_repository_that_everyone_can_read_needs_no_token() {
    let runtime = Runtime::new().unwrap();
    let internet = start_internet(&runtime);
    commit_notes(&internet, OPEN, "first\n");
    let folders = with_internet(&internet);
    folders.install("acp_mock", &works_with_git());
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let rules = GitRules {
        fetch: Rule::Ask,
        push: PushRule::Allow,
        delete: Rule::Deny,
    };
    let tool = add_tool_without_token(&mut client, rules);

    let open = start_chat(&mut client, tool, OPEN);
    prompt(&mut client, open, "fetch");
    let question = answer_next(&mut client, open, "allow_once");
    assert!(question.contains("may this chat read"), "{question}");
    let fetched = finished_turns(&mut client, open, 1).spoken();
    assert_eq!(fetched, "ok;");
    assert_eq!(contents(&folders, open, "notes"), "first\n");
    prompt(&mut client, open, "push");
    let pushed = finished_turns(&mut client, open, 2).spoken();
    let no_token = "git.example.com has no access token. Add one on the Tools page";
    assert!(pushed.contains(no_token), "{pushed}");
    assert_eq!(runtime.block_on(internet.refs(OPEN)), ["refs/heads/main"]);

    let private = start_chat(&mut client, tool, HARBOUR);
    prompt(&mut client, private, "fetch");
    assert_eq!(
        why_not_cloned(&mut client, private),
        format!("Git could not clone {HARBOUR}. {no_token}.")
    );
    let calls = internet.calls.lock().unwrap();
    assert!(calls.iter().all(|call| call.login.is_none()));
}

#[test]
fn a_refused_token_is_not_followed_by_a_try_without_one() {
    let runtime = Runtime::new().unwrap();
    let internet = start_internet(&runtime);
    let folders = with_internet(&internet);
    folders.install("acp_mock", &works_with_git());
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let rules = GitRules {
        fetch: Rule::Allow,
        ..GitRules::DENY
    };
    let tool = add_tool_without_token(&mut client, rules);
    set_token(&mut client, tool, "expired-made-up-token").unwrap();

    let chat = start_chat(&mut client, tool, HARBOUR);
    prompt(&mut client, chat, "fetch");
    let reason = why_not_cloned(&mut client, chat);
    assert!(reason.contains("refuses the login"), "{reason}");
    assert!(!reason.contains("unable to access"), "{reason}");
    let calls = internet.calls.lock().unwrap();
    let of_git = calls.iter().filter(|call| call.address.contains(HARBOUR));
    let logins: Vec<_> = of_git.map(|call| call.login.is_some()).collect();
    assert!(!logins.is_empty());
    assert!(logins.iter().all(|has_login| *has_login));
}

/// The whole internet, the local network, open ports and all variables, so that the sandbox
/// does not look at connections.
fn open() -> Policy {
    let mut policy = isolated();
    policy.limits.internet.value = Sites::Any;
    policy.limits.local_network.value = true;
    policy.limits.open_ports.value = true;
    policy.limits.environment.value = Environment::All;
    policy
}

fn a_later_git_server_is_reached_through_runtime(limit: impl Fn(&mut Client)) {
    let runtime = Runtime::new().unwrap();
    let internet = start_internet(&runtime);
    let mut folders = with_internet(&internet).with_sandbox();
    folders.go_past_proxies_to("git.example.com,github.com");
    folders.install("acp_mock", &works_with_git());
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    limit(&mut client);
    let rules = GitRules {
        fetch: Rule::Ask,
        ..GitRules::DENY
    };
    let first = add_tool(&mut client, rules);
    let chat = start_chat(&mut client, first, HARBOUR);
    let refuses = |client: &mut Client, work: &str, turns: usize| {
        prompt(client, chat, work);
        let question = answer_next(client, chat, "reject");
        assert!(question.contains("may this chat read"), "{question}");
        let refused = finished_turns(client, chat, turns).spoken();
        let said = refused.matches("A person did not allow this").count();
        assert_eq!(said, turns, "{refused}");
    };
    refuses(&mut client, "fetch", 1);

    let later = GitToolId::generate();
    set_token(&mut client, later, TOKEN).unwrap();
    let tools = [(first, ADDRESS), (later, "https://github.com")];
    let tools = tools.map(|(id, address)| {
        let tool = git::GitTool {
            no_group_rules: rules,
            ..tool(address)
        };
        (id, tool)
    });
    save(&mut client, tools).unwrap();
    client.follow_until(chat, |it| {
        let ended = it.pick(|event| matches!(event, Event::AgentExited(_)).then_some(()));
        !ended.is_empty()
    });
    refuses(&mut client, "other", 2);
}

#[test]
fn a_git_server_that_the_machine_reaches_without_a_proxy_goes_through_runtime() {
    a_later_git_server_is_reached_through_runtime(free_throwaway_chats);
}

#[test]
fn a_git_server_that_the_machine_reaches_without_a_proxy_goes_through_runtime_in_a_sandbox() {
    a_later_git_server_is_reached_through_runtime(|client| {
        limit_throwaway_chats(client, &open());
    });
}

fn the_first_git_server_counts_for_an_agent_that_runs(limit: impl Fn(&mut Client), starts: usize) {
    let runtime = Runtime::new().unwrap();
    let internet = start_internet(&runtime);
    let folders = with_internet(&internet).with_sandbox();
    folders.install("acp_mock", &works_with_git());
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    limit(&mut client);
    let start = StartChat {
        folder: ChatFolder::Throwaway,
        ..start_in(Path::new("/"))
    };
    let chat = start.chat;
    client.ask(Command::StartChat(start)).unwrap();
    says(&mut client, chat, "hello", 1, "");
    let settings = folders.data().join("git").join(chat.to_string());
    let settings = settings.join("agent/settings");
    let is_told = |address: &str, expected: bool| {
        let read = || fs::read_to_string(&settings).unwrap();
        wait_until(read, |it| it.contains(address) == expected);
    };
    let count_starts = |transcript: &Transcript| {
        let starts = |event| matches!(event, Event::AgentStarting(_)).then_some(());
        transcript.pick(starts).len()
    };
    let agents =
        |client: &mut Client, turns: usize| count_starts(&finished_turns(client, chat, turns));

    let rules = GitRules {
        fetch: Rule::Allow,
        ..GitRules::DENY
    };
    let first = GitToolId::generate();
    set_token(&mut client, first, TOKEN).unwrap();
    let first = (
        first,
        git::GitTool {
            no_group_rules: rules,
            ..tool(ADDRESS)
        },
    );
    save(&mut client, [first.clone()]).unwrap();
    is_told(ADDRESS, true);

    says(&mut client, chat, "clone", 2, "ok;");
    assert_eq!(agents(&mut client, 2), starts);

    let second = (GitToolId::generate(), tool("https://git.example.org"));
    save(&mut client, [first.clone(), second]).unwrap();
    is_told("git.example.org", true);
    says(&mut client, chat, "clone", 3, "ok;ok;");

    save(&mut client, []).unwrap();
    is_told(ADDRESS, false);
    says(&mut client, chat, "hello", 4, "ok;ok;");

    set_token(&mut client, first.0, TOKEN).unwrap();
    save(&mut client, [first]).unwrap();
    is_told(ADDRESS, true);
    says(&mut client, chat, "clone", 5, "ok;ok;ok;");

    fs::remove_file(folders.runtime().join("proxy.port")).unwrap();
    prompt(&mut client, chat, "clone");
    let transcript = client.follow_until(chat, |it| {
        let ended = it.pick(|event| matches!(event, Event::TurnEnded(_)).then_some(()));
        ended.len() == 6 || count_starts(it) > starts
    });
    assert_eq!(count_starts(&transcript), starts);
    assert!(transcript.spoken().ends_with("ok;ok;ok;ok;"));
}

#[test]
fn the_first_git_server_counts_for_an_agent_that_runs_without_a_sandbox() {
    the_first_git_server_counts_for_an_agent_that_runs(free_throwaway_chats, 1);
}

#[test]
fn the_first_git_server_counts_for_an_agent_that_runs_in_a_sandbox() {
    let limit = |client: &mut Client| limit_throwaway_chats(client, &isolated());
    the_first_git_server_counts_for_an_agent_that_runs(limit, 2);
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

const ANY: GitRules = GitRules {
    fetch: Rule::Allow,
    push: PushRule::Allow,
    delete: Rule::Allow,
};
const HARVEST: &str = "sam/harvest";
/// Made up.
const OURS: &str = "glpat-made-up-ours";
const THEIRS: &str = "glpat-made-up-theirs";
const BOTH: [(&str, &str, GitRules); 2] =
    [("Atlas GitLab", OURS, ANY), ("Orion GitLab", THEIRS, ANY)];

/// One machine and its agent, with a tool for each of these at the same address: its name,
/// its token, and the rules of chats without a group.
fn with_tools(
    internet: &Internet,
    tools: [(&str, &str, GitRules); 2],
) -> (Folders, Server, Client, [(GitToolId, git::GitTool); 2]) {
    let folders = with_internet(internet);
    folders.install("acp_mock", &works_with_git());
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    free_throwaway_chats(&mut client);
    let mut names = GitToolNames::default();
    let tools = tools.map(|(name, token, rules)| {
        let id = GitToolId::generate();
        names.0.insert(id, name.to_owned());
        set_token(&mut client, id, token).unwrap();
        let tool = git::GitTool {
            ssh_addresses: [SSH.to_owned()].into(),
            no_group_rules: rules,
            ..tool(ADDRESS)
        };
        (id, tool)
    });
    change(&mut client, names_id(), &names).unwrap();
    save(&mut client, tools.clone()).unwrap();
    (folders, server, client, tools)
}

/// Whose login each request of Git for this had.
fn logins(internet: &Internet, address: &str) -> Vec<&'static str> {
    let calls = internet.calls.lock().unwrap();
    let calls = calls.iter().filter(|call| call.address.contains(address));
    let logins = calls.map(|call| {
        let known = [OURS, THEIRS].into_iter();
        let mut known = known.filter(|it| call.login == Some(basic_of(it)));
        known.next().unwrap_or("nobody")
    });
    logins.collect()
}

fn says_whose_tokens_they_are(internet: &Internet) {
    let user = json!({ "username": "sam" }).to_string();
    internet.say("git.example.com/api/v4/user", 200, &[], &user);
    let scopes = json!({ "scopes": ["write_repository"], "expires_at": null }).to_string();
    let about = "git.example.com/api/v4/personal_access_tokens/self";
    internet.say(about, 200, &[], &scopes);
}

fn states(client: &mut Client) -> Vec<ToolState> {
    match client.ask(Command::Git(git::Request::ListTools)).unwrap() {
        Reply::Git(git::Reply::Tools(tools)) => tools.into_iter().map(|it| it.state).collect(),
        reply => panic!("expected tools, got {reply:?}"),
    }
}

#[test]
fn a_chat_of_another_machine_reads_with_one_token_and_pushes_with_the_other() {
    let runtime = Runtime::new().unwrap();
    let internet = start_internet(&runtime);
    commit_notes(&internet, HARVEST, "first\n");
    says_whose_tokens_they_are(&internet);
    internet.grant(OURS, HARBOUR, false);
    internet.grant(THEIRS, HARBOUR, true);
    internet.grant(THEIRS, HARVEST, true);
    let asks = GitRules {
        push: PushRule::Ask,
        ..ANY
    };
    let (_folders, _atlas, mut on_atlas, [(ours, _), (theirs, _)]) = with_tools(
        &internet,
        [("Atlas GitLab", OURS, ANY), ("Orion GitLab", THEIRS, asks)],
    );
    let at_orion = Folders::with_proxy();
    at_orion.install("acp_mock", &works_with_git());
    let orion = Server::start(&at_orion);
    let mut on_orion = orion.connect();
    on_orion.wait_at_most(WITHIN);
    join(&mut on_atlas, &mut on_orion, "orion", Role::Worker);

    let chat = start_chat(&mut on_orion, ours, HARBOUR);
    says(&mut on_orion, chat, "fetch", 1, "ok;");
    commit_notes(&internet, HARBOUR, "second\n");
    says(&mut on_orion, chat, "fetch", 2, "ok;ok;");
    prompt(&mut on_orion, chat, "push");
    let question = answer_next(&mut on_orion, chat, "allow_once");
    assert!(question.contains("Branches: topic"), "{question}");
    finished_turns(&mut on_orion, chat, 3);
    prompt(&mut on_orion, chat, "push");
    answer_next(&mut on_orion, chat, "allow_once");
    let spoken = finished_turns(&mut on_orion, chat, 4).spoken();
    assert_eq!(spoken, "ok;ok;ok;ok;");

    let done = actions(&mut on_atlas, chat).into_iter();
    let done: Vec<_> = done.map(|it| (it.action, it.tool, it.outcome)).collect();
    let expected = [
        (Action::Push, theirs, Outcome::Succeeded),
        (Action::Push, theirs, Outcome::Succeeded),
        (Action::Fetch, ours, Outcome::Succeeded),
        (Action::Clone, ours, Outcome::Succeeded),
    ];
    assert_eq!(done, expected);
    let pushes = logins(&internet, "harbour.git/info/refs?service=git-receive-pack");
    assert_eq!(pushes, [OURS, THEIRS, THEIRS, THEIRS]);

    let other = start_chat(&mut on_orion, ours, HARVEST);
    says(&mut on_orion, other, "fetch", 1, "ok;");
    let clone = actions(&mut on_atlas, other).pop().unwrap();
    assert_eq!((clone.action, clone.tool), (Action::Clone, theirs));
    let signed_in = [ToolState::SignedIn, ToolState::SignedIn];
    wait_until(|| states(&mut on_atlas), |states| *states == signed_in);
}

#[test]
fn a_token_that_a_group_may_not_use_is_never_tried_for_it() {
    let runtime = Runtime::new().unwrap();
    let internet = start_internet(&runtime);
    internet.grant(OURS, HARBOUR, true);
    internet.grant(THEIRS, HARBOUR, true);
    let (_folders, _server, mut client, mut tools) = with_tools(
        &internet,
        [
            ("Atlas GitLab", OURS, GitRules::DENY),
            ("Orion GitLab", THEIRS, ANY),
        ],
    );
    let ours = tools[0].0;
    let studio = GroupId::generate();
    let route = route(&mut client);
    let settings = Group {
        name: "Studio".to_owned(),
        routes: [route].into(),
        default_route: Some(route),
        ..no_group(&mut client)
    };
    change(&mut client, SettingId::Group(Some(studio)), &settings).unwrap();
    tools[0].1.rules.insert(studio, ANY);
    save(&mut client, tools).unwrap();

    let chat = start_chat(&mut client, ours, HARBOUR);
    says(&mut client, chat, "push", 1, "ok;");
    let used = logins(&internet, HARBOUR);
    assert!(used.iter().all(|login| *login == THEIRS), "{used:?}");

    internet.calls.lock().unwrap().clear();
    let start = StartChat {
        group: Some(studio),
        ..start_with(&format!("{ADDRESS}/{HARBOUR}.git"), ours)
    };
    let of_studio = start.chat;
    client.ask(Command::StartChat(start)).unwrap();
    prompt(&mut client, of_studio, "fetch");
    let is_cloned = |event: &Event| matches!(event, Event::RepositoryCloned(_));
    client.follow_until(of_studio, |it| it.events().iter().any(is_cloned));
    let used = logins(&internet, HARBOUR);
    assert!(used.iter().all(|login| *login == OURS), "{used:?}");
}

#[test]
fn one_token_goes_on_after_the_other_is_removed_and_a_new_one_is_tried() {
    let runtime = Runtime::new().unwrap();
    let internet = start_internet(&runtime);
    internet.grant(OURS, HARBOUR, true);
    internet.grant(THEIRS, HARBOUR, true);
    let (_folders, _server, mut client, tools) = with_tools(&internet, BOTH);
    let [(ours, _), (theirs, _)] = tools.clone();
    let chat = start_chat(&mut client, ours, HARBOUR);
    says(&mut client, chat, "fetch", 1, "ok;");
    commit_notes(&internet, HARBOUR, "second\n");

    save(&mut client, [tools[1].clone()]).unwrap();
    says(&mut client, chat, "fetch", 2, "ok;ok;");
    commit_notes(&internet, HARBOUR, "third\n");
    set_token(&mut client, ours, OURS).unwrap();
    save(&mut client, tools).unwrap();
    says(&mut client, chat, "fetch", 3, "ok;ok;ok;");
    commit_notes(&internet, HARBOUR, "fourth\n");
    set_token(&mut client, ours, "glpat-made-up-other").unwrap();
    says(&mut client, chat, "fetch", 4, "ok;ok;ok;ok;");

    let done = actions(&mut client, chat).into_iter();
    let done: Vec<_> = done.rev().map(|it| it.tool).collect();
    assert_eq!(done, [ours, theirs, ours, theirs]);
}

#[test]
fn a_push_that_the_server_refuses_has_the_next_token_the_next_time() {
    let runtime = Runtime::new().unwrap();
    let internet = start_internet(&runtime);
    internet.grant(OURS, HARBOUR, true);
    internet.grant(THEIRS, HARBOUR, true);
    let push = "/studio/harbour.git/git-receive-pack";
    internet.say(&format!("git.example.com{push}"), 403, &[], "");
    let (_folders, _server, mut client, [(ours, _), _]) = with_tools(&internet, BOTH);
    let chat = start_chat(&mut client, ours, HARBOUR);

    for turn in 1..=3 {
        prompt(&mut client, chat, "push");
        finished_turns(&mut client, chat, turn);
    }

    assert_eq!(logins(&internet, push), [OURS, THEIRS, OURS]);
}

#[test]
fn a_repository_that_no_token_reaches_is_told_from_a_server_that_fails() {
    let runtime = Runtime::new().unwrap();
    let internet = start_internet(&runtime);
    let (_folders, _server, mut client, [(ours, _), _]) = with_tools(&internet, BOTH);

    let chat = start_chat(&mut client, ours, HARBOUR);
    prompt(&mut client, chat, "fetch");
    let refused = why_not_cloned(&mut client, chat);
    let tried = "None of the access tokens that this chat may use reaches studio/harbour. Runtime tried Atlas GitLab, Orion GitLab";
    assert!(refused.contains(tried), "{refused}");
    assert_eq!(logins(&internet, HARBOUR), [OURS, THEIRS]);

    let list = "/sam/harvest.git/info/refs?service=git-upload-pack";
    let echo = format!("{OURS} {THEIRS}");
    internet.say(&format!("git.example.com{list}"), 503, &[], &echo);
    let chat = start_chat(&mut client, ours, HARVEST);
    prompt(&mut client, chat, "fetch");
    let failed = why_not_cloned(&mut client, chat);
    let problem =
        "Atlas GitLab did not say who may use sam/harvest. The server answered with status 503";
    assert!(failed.contains(problem), "{failed}");
    assert_eq!(logins(&internet, list), [OURS]);
    for told in [refused, failed] {
        assert!(!told.contains("glpat"), "{told}");
    }
}

#[test]
fn the_tokens_for_another_repository_than_the_one_of_the_chat_are_tried_in_the_order_of_their_names()
 {
    let runtime = Runtime::new().unwrap();
    let internet = start_internet(&runtime);
    commit_notes(&internet, HARVEST, "first\n");
    for (token, repository) in [(OURS, HARVEST), (OURS, HARBOUR), (THEIRS, HARBOUR)] {
        internet.grant(token, repository, true);
    }
    let named = [("Willow GitLab", OURS, ANY), ("Atlas GitLab", THEIRS, ANY)];
    let (_folders, _server, mut client, [(ours, _), _]) = with_tools(&internet, named);

    let chat = start_chat(&mut client, ours, HARVEST);
    says(&mut client, chat, "ssh", 1, "ok;");

    let used = logins(&internet, HARBOUR);
    assert!(!used.is_empty());
    assert!(used.iter().all(|login| *login == THEIRS), "{used:?}");
}
