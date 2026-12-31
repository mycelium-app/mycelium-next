#![allow(clippy::unwrap_used)]

mod server;

use std::{
    fs,
    io::Write,
    os::unix::fs::symlink,
    path::{Path, PathBuf},
    process::Command as Program,
};

use runtime_protocol::{
    command::{Command, ErrorReason, Reply, StartChat},
    id::{ChatId, HarnessId, MachineId, Mark},
    log::{AcpSide, AgentChoice, ChatFolder, Event, SessionOrigin, Status},
    raw::RawJson,
    settings::{
        Files, FolderUse, GroupPolicy, Internet, LimitChoices, Login, LoginSource, Role, Rule,
        SettingId, TokenLogin,
    },
};
use runtime_server::copies::Copies;
use serde_json::{Value, json};

use crate::server::{
    Client, ENFORCES_NOTHING, Folders, OPEN_SANDBOX, Server, Transcript,
    agent::{FINISHES, agent},
    network::{
        WITHIN, a_deleted_worktree_comes_back, a_missing_folder_pauses_its_chat, change,
        create_network, finished_turns, git, join, moved, no_group, paused, prompt, start_in,
        wait_until,
    },
    policy::{free_throwaway_chats, isolated, limit_all_chats, limit_throwaway_chats},
};

/// Says whether it can read what the test put beside the server, and whether it
/// can write in its own folder.
fn tries_files(secret: &str) -> String {
    agent(&format!(
        r#"answer '"messageId":"m1"'
      state '"running"'
      if /bin/cat '{secret}' > /dev/null 2>&1; then say "read;"; else say "closed;"; fi
      if echo mine > own.txt; then say "wrote;"; fi
      state '"idle","stopReason":"end_turn"'"#
    ))
}

/// Opens a site that no policy lists and says what came back.
fn opens_a_site() -> String {
    agent(
        r#"answer '"messageId":"m1"'
      state '"running"'
      say "$(/usr/bin/curl -s -o /dev/null --max-time 60 -w '%{http_code}' http://unlisted.invalid/);"
      state '"idle","stopReason":"end_turn"'"#,
    )
}

fn set_limits(client: &mut Client, chat: ChatId, internet: Internet) -> Result<(), ErrorReason> {
    let limits = LimitChoices {
        internet: Some(internet),
        ..LimitChoices::default()
    };
    let answer = client.ask(Command::SetLimits { chat, limits });
    answer.map(drop).map_err(|error| error.reason)
}

fn agents_started(transcript: &Transcript) -> usize {
    let starts = transcript.pick(|event| matches!(event, Event::AgentStarting(_)).then_some(()));
    starts.len()
}

fn starts_in_a_sandbox(transcript: &Transcript) -> Vec<bool> {
    transcript.pick(|event| match event {
        Event::AgentStarting(starting) => Some(starting.sandboxed),
        _ => None,
    })
}

/// The messages of Runtime itself, each with its place in the log.
fn asked_by_runtime(transcript: &Transcript) -> Vec<(Mark, Value)> {
    let entries = transcript.entries().iter();
    let messages = entries.filter_map(|entry| match entry.read().unwrap()? {
        Event::AcpMessage(acp) if acp.from == AcpSide::Runtime => {
            Some((entry.mark(), acp.message.read().unwrap()))
        }
        _ => None,
    });
    messages.collect()
}

fn answer(client: &mut Client, chat: ChatId, request: Mark, option: &str) {
    let result = json!({ "outcome": { "outcome": "selected", "optionId": option } });
    let answer = Command::AnswerAgent {
        chat,
        request,
        result: RawJson::of(&result).unwrap(),
    };
    client.ask(answer).unwrap();
}

/// A chat whose agent waits for a person, and what it was asked.
fn waiting_chat(client: &mut Client) -> (ChatId, Mark, Value) {
    create_network(client, "atlas");
    limit_throwaway_chats(client, &isolated());
    let chat = client.start_chat();
    set_limits(client, chat, Internet::Listed).unwrap();
    prompt(client, chat, "open it");
    let transcript = client.follow_until(chat, |it| !asked_by_runtime(it).is_empty());
    let (mark, message) = asked_by_runtime(&transcript).remove(0);
    (chat, mark, message)
}

#[test]
fn an_agent_with_a_policy_reaches_its_folder_and_nothing_else() {
    let folders = Folders::new().with_sandbox();
    let outside = tempfile::tempdir().unwrap();
    let secret = outside.path().join("secret.txt");
    fs::write(&secret, "made up").unwrap();
    folders.install("acp_mock", &tries_files(secret.to_str().unwrap()));
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    free_throwaway_chats(&mut client);
    let free = client.start_chat();
    prompt(&mut client, free, "look");
    let without = client.follow_until(free, |it| it.spoken().contains("wrote;"));
    assert_eq!(without.spoken(), "read;wrote;");
    limit_throwaway_chats(&mut client, &isolated());

    prompt(&mut client, free, "look again");
    let limited = client.start_chat();
    prompt(&mut client, limited, "look");

    let with = client.follow_until(limited, |it| it.spoken().contains("wrote;"));
    assert_eq!(with.spoken(), "closed;wrote;");
    let later = client.follow_until(free, |it| it.spoken().matches("wrote;").count() == 2);
    assert_eq!(later.spoken(), "read;wrote;closed;wrote;");
    assert_eq!(agents_started(&later), 2);
}

#[test]
fn an_agent_with_a_policy_can_only_read_the_version_that_was_installed_without_nix() {
    let mut folders = Folders::new().with_sandbox();
    let version = folders.install_without_nix();
    let tool = version.join("tools/made_up");
    fs::create_dir_all(tool.parent().unwrap()).unwrap();
    fs::write(&tool, "made up").unwrap();
    let secret = folders.data().join("secret.txt");
    fs::write(&secret, "made up").unwrap();
    let tries = format!(
        r#"answer '"messageId":"m1"'
      state '"running"'
      if /bin/cat '{tool}' > /dev/null; then say "read;"; fi
      if echo changed > '{tool}'; then say "changed;"; fi
      if /bin/rm -f '{tool}'; then say "deleted;"; fi
      if echo mine > '{tool}.new'; then say "added;"; fi
      if /bin/cat '{secret}' > /dev/null; then say "read the data;"; fi
      state '"idle","stopReason":"end_turn"'"#,
        tool = tool.display(),
        secret = secret.display(),
    );
    folders.install("acp_mock", &agent(&tries));
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    for files in [Files::FolderOnly, Files::WholeMachine] {
        let mut policy = isolated();
        policy.limits.files.value = files;
        limit_throwaway_chats(&mut client, &policy);
        let chat = client.start_chat();

        prompt(&mut client, chat, "try it");

        let transcript = finished_turns(&mut client, chat, 1);
        assert_eq!(transcript.spoken(), "read;");
    }

    assert_eq!(fs::read_to_string(&tool).unwrap(), "made up");
}

#[test]
fn an_isolated_chat_changes_files_in_its_folder_and_reads_none_beside_it() {
    let folders = Folders::new().with_sandbox();
    let around = tempfile::tempdir().unwrap();
    let work = around.path().join("work");
    fs::create_dir(&work).unwrap();
    let secret = around.path().join("secret.txt");
    fs::write(&secret, "made up").unwrap();
    folders.install("acp_mock", &tries_files(secret.to_str().unwrap()));
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let start = start_in(&work);
    let chat = start.chat;
    client.ask(Command::StartChat(start)).unwrap();
    prompt(&mut client, chat, "look");
    let free = finished_turns(&mut client, chat, 1);
    assert_eq!(free.spoken(), "read;wrote;");
    fs::remove_file(work.join("own.txt")).unwrap();
    let mut group = no_group(&mut client);
    group.folder_policy = GroupPolicy::Isolated;
    change(&mut client, SettingId::Group(None), &group).unwrap();

    prompt(&mut client, chat, "look again");

    let transcript = finished_turns(&mut client, chat, 2);
    assert_eq!(transcript.spoken(), "read;wrote;closed;wrote;");
    assert_eq!(starts_in_a_sandbox(&transcript), [false, true]);
    assert!(work.join("own.txt").exists());
}

#[test]
fn a_chat_in_a_worktree_says_once_that_its_policy_keeps_git_from_working() {
    let folders = Folders::new().with_sandbox();
    folders.install("acp_mock", &tries_files("/nothing"));
    let around = tempfile::tempdir().unwrap();
    let around = around.path().canonicalize().unwrap();
    let [main, worktree] = ["atlas", "orion"].map(|name| around.join(name));
    fs::create_dir(&main).unwrap();
    git(&main, &["init", "-q"]);
    git(&main, &["commit", "-q", "--allow-empty", "-m", "first"]);
    let place = worktree.to_str().unwrap();
    git(&main, &["worktree", "add", "-q", place]);
    let repository = main.join(".git").to_str().unwrap().to_owned();
    let notices = |transcript: &Transcript| {
        transcript.pick(|event| match event {
            Event::GitOutOfReach(notice) => Some(notice.detail),
            _ => None,
        })
    };
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    limit_all_chats(&mut client, &isolated());
    let first_turn_in = |client: &mut Client, folder: &Path| {
        let start = start_in(folder);
        let chat = start.chat;
        client.ask(Command::StartChat(start)).unwrap();
        prompt(client, chat, "look");
        (chat, finished_turns(client, chat, 1))
    };

    let (chat, _) = first_turn_in(&mut client, &worktree);
    set_limits(&mut client, chat, Internet::Listed).unwrap();
    prompt(&mut client, chat, "look again");
    let closed = finished_turns(&mut client, chat, 2);
    let (_, ordinary) = first_turn_in(&mut client, &main);
    let mut policy = isolated();
    policy.name = "With the repository".to_owned();
    policy.limits.extra_folders.value = [(repository.clone(), FolderUse::Change)].into();
    limit_all_chats(&mut client, &policy);
    let (_, open) = first_turn_in(&mut client, &worktree);

    let said = notices(&closed);
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].contains(&repository), "{said:?}");
    assert_eq!(agents_started(&closed), 2);
    assert_eq!(closed.spoken(), "closed;wrote;closed;wrote;");
    assert_eq!(notices(&ordinary), Vec::<String>::new());
    assert_eq!(notices(&open), Vec::<String>::new());
}

fn not_enforced(transcript: &Transcript) -> Vec<String> {
    transcript.pick(|event| match event {
        Event::NotEnforced(missing) => Some(missing.detail),
        _ => None,
    })
}

#[test]
fn a_chat_says_what_its_machine_does_not_enforce_whenever_that_changes() {
    let folders = Folders::new();
    folders.install("acp_mock", &agent(FINISHES));
    let mut chat = None;
    let mut said = Vec::new();
    let fewer = ENFORCES_NOTHING.replace("\"Namespaces do not work here.\"", "null");
    let sandboxes = [ENFORCES_NOTHING, ENFORCES_NOTHING, &fewer];
    for (turn, sandbox) in (1..).zip(sandboxes) {
        folders.install(OPEN_SANDBOX, sandbox);
        let server = Server::start(&folders);
        let mut client = server.connect();
        client.wait_at_most(WITHIN);
        let chat = *chat.get_or_insert_with(|| {
            create_network(&mut client, "atlas");
            client.start_chat()
        });
        prompt(&mut client, chat, "work");
        let transcript = finished_turns(&mut client, chat, turn);
        assert_eq!(agents_started(&transcript), turn);
        said.push(not_enforced(&transcript));
        server.kill();
        folders.kill_agents();
    }

    let both = "Namespaces do not work here. Limits do not work here.";
    assert_eq!(said[0], [both]);
    assert_eq!(said[1], [both]);
    assert_eq!(said[2], [both, "Limits do not work here."]);
}

#[test]
fn a_machine_is_checked_again_when_an_agent_starts_after_a_check_that_failed() {
    let folders = Folders::new();
    folders.install("acp_mock", &agent(FINISHES));
    let fails_once = r#"check-machine ]; then
  if [ ! -e "$0.failed" ]; then
    : > "$0.failed"
    exit 1
  fi"#;
    let sandbox = ENFORCES_NOTHING.replace("check-machine ]; then", fails_once);
    folders.install(OPEN_SANDBOX, &sandbox);
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let gaps = |client: &mut Client| client.machines().remove(0).sandbox_gaps;
    let unknown = wait_until(|| gaps(&mut client), |gaps| !gaps.is_empty());
    assert!(
        unknown[0].contains("The check of what this machine can enforce failed"),
        "{unknown:?}"
    );
    let chat = client.start_chat();

    prompt(&mut client, chat, "work");

    let transcript = finished_turns(&mut client, chat, 1);
    let expected = ["Namespaces do not work here.", "Limits do not work here."];
    assert_eq!(not_enforced(&transcript), [expected.join(" ")]);
    wait_until(|| gaps(&mut client), |gaps| *gaps == expected);
}

#[test]
fn a_file_that_the_server_makes_later_is_hidden_from_an_agent_with_the_whole_machine() {
    let folders = Folders::new().with_sandbox();
    let later = folders.data().join("later.txt");
    folders.install("acp_mock", &tries_files(later.to_str().unwrap()));
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let mut policy = isolated();
    policy.limits.files.value = Files::WholeMachine;
    limit_throwaway_chats(&mut client, &policy);
    let chat = client.start_chat();
    prompt(&mut client, chat, "look");
    finished_turns(&mut client, chat, 1);
    fs::write(&later, "made up").unwrap();

    prompt(&mut client, chat, "look again");

    let transcript = finished_turns(&mut client, chat, 2);
    assert_eq!(transcript.spoken(), "closed;wrote;closed;wrote;");
    assert_eq!(agents_started(&transcript), 1);
}

#[test]
fn an_agent_with_the_whole_machine_cannot_change_a_program_of_runtime() {
    let around = tempfile::tempdir().unwrap();
    let [programs, other] = ["programs", "other"].map(|name| around.path().join(name));
    for folder in [&programs, &other] {
        fs::create_dir(folder).unwrap();
    }

    let program = programs.join("runtime_mcp");
    fs::write(&program, "made up").unwrap();
    let folders = Folders::new().with_sandbox().with_mcp_at(program.clone());
    let tries = format!(
        r#"answer '"messageId":"m1"'
      state '"running"'
      if echo changed > '{program}'; then say "changed;"; fi
      if /bin/mv '{program}' '{other}/moved'; then say "moved;"; fi
      if /bin/rm -f '{program}'; then say "deleted;"; fi
      if echo mine > '{other}/made'; then say "wrote;"; fi
      state '"idle","stopReason":"end_turn"'"#,
        program = program.display(),
        other = other.display(),
    );
    folders.install("acp_mock", &agent(&tries));
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let mut policy = isolated();
    policy.limits.files.value = Files::WholeMachine;
    limit_throwaway_chats(&mut client, &policy);
    let chat = client.start_chat();

    prompt(&mut client, chat, "change it");

    let transcript = finished_turns(&mut client, chat, 1);
    assert_eq!(transcript.spoken(), "wrote;");
    assert_eq!(fs::read_to_string(&program).unwrap(), "made up");
}

#[test]
fn no_agent_with_a_policy_starts_where_it_could_change_a_program_of_runtime() {
    let work = tempfile::tempdir().unwrap();
    let program = work.path().join("runtime_mcp");
    fs::write(&program, "made up").unwrap();
    let folders = Folders::new().with_sandbox().with_mcp_at(program);
    folders.install("acp_mock", &tries_files("/nothing"));
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    limit_all_chats(&mut client, &isolated());
    let start = start_in(work.path());
    let chat = start.chat;
    client.ask(Command::StartChat(start)).unwrap();

    prompt(&mut client, chat, "look");

    let why = |event| match event {
        Event::AgentExited(exited) => Some(exited.detail),
        _ => None,
    };
    let transcript = client.follow_until(chat, |it| !it.pick(why).is_empty());
    let reasons = transcript.pick(why);
    assert!(reasons[0].contains("Runtime's own programs"), "{reasons:?}");
    assert_eq!(transcript.spoken(), "");
}

#[test]
fn a_chat_with_a_policy_says_that_its_folder_is_gone_and_goes_on_once_it_is_back() {
    let folders = Folders::new().with_sandbox();
    folders.install("acp_mock", &tries_files("/nothing"));
    a_missing_folder_pauses_its_chat(&folders, |client| limit_all_chats(client, &isolated()));
}

#[test]
fn a_folder_replaced_by_a_link_is_not_opened_for_a_chat_with_a_policy() {
    let folders = Folders::new().with_sandbox();
    folders.install("acp_mock", &tries_files("/nothing"));
    let around = tempfile::tempdir().unwrap();
    let around = around.path().canonicalize().unwrap();
    let [work, extra, private] = ["work", "extra", "private"].map(|name| around.join(name));
    for folder in [&work, &extra, &private] {
        fs::create_dir(folder).unwrap();
    }

    let shortcut = around.join("shortcut");
    symlink(&work, &shortcut).unwrap();
    let mut policy = isolated();
    let used = [(extra.to_str().unwrap().to_owned(), FolderUse::Read)];
    policy.limits.extra_folders.value = used.into();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    limit_all_chats(&mut client, &policy);
    let start = start_in(&shortcut);
    let chat = start.chat;
    client.ask(Command::StartChat(start.clone())).unwrap();
    client.ask(Command::StartChat(start)).unwrap();
    prompt(&mut client, chat, "look");
    finished_turns(&mut client, chat, 1);
    assert!(work.join("own.txt").exists());

    fs::remove_dir_all(&work).unwrap();
    symlink(&private, &work).unwrap();
    prompt(&mut client, chat, "look again");
    let pauses = client.follow_until(chat, |it| !it.pick(paused).is_empty());
    let pauses = pauses.pick(paused);
    let leads_to = format!("leads to {}", private.display());
    assert!(pauses[0].contains(&leads_to), "{pauses:?}");
    assert!(!private.join("own.txt").exists());

    fs::remove_dir(&extra).unwrap();
    symlink(&private, &extra).unwrap();
    let other = client.start_chat();
    prompt(&mut client, other, "look");
    let transcript = client.follow_until(other, |it| !it.pick(paused).is_empty());
    let pauses = transcript.pick(paused);
    assert!(pauses[0].contains(extra.to_str().unwrap()), "{pauses:?}");
    assert_eq!(agents_started(&transcript), 0);
}

#[test]
fn a_chat_with_a_policy_does_not_run_in_a_folder_that_holds_runtimes_own_files() {
    let folders = Folders::new().with_sandbox();
    folders.install("codex-acp", &tries_files("/nothing"));
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    limit_all_chats(&mut client, &isolated());

    for folder in [folders.home().to_owned(), folders.data().join("logins")] {
        fs::create_dir_all(&folder).unwrap();
        let mut start = start_in(&folder);
        start.agent = Some(AgentChoice {
            harness: HarnessId::new("codex"),
            model: None,
        });
        let chat = start.chat;
        client.ask(Command::StartChat(start)).unwrap();
        prompt(&mut client, chat, "look");

        let transcript = client.follow_until(chat, |it| !it.pick(paused).is_empty());
        let pauses = transcript.pick(paused);
        assert!(pauses[0].contains("Runtime itself"), "{pauses:?}");
        assert_eq!(agents_started(&transcript), 0);
    }
}

#[test]
fn a_person_hears_whether_a_command_would_find_its_login() {
    let folders = Folders::new().with_sandbox();
    let server = Server::start(&folders);
    let mut client = server.connect();
    let mut check = |source| {
        let login = Login::Token(TokenLogin {
            source,
            variable: "GH_TOKEN".to_owned(),
            address: "https://api.example.com".to_owned(),
            header: "Authorization".to_owned(),
            format: "Bearer {}".to_owned(),
            requests: Vec::new(),
            other_requests: Rule::Allow,
        });
        let machine = MachineId::new("atlas");
        client.ask(Command::CheckCommandLogin { machine, login })
    };
    let file = folders.home().join("token");
    let in_file = LoginSource::File(file.to_str().unwrap().to_owned());

    let missing = check(in_file.clone()).unwrap_err();
    assert!(missing.message.contains("cannot be opened"), "{missing:?}");
    fs::write(&file, "made-up-token").unwrap();
    assert_eq!(check(in_file), Ok(Reply::Done));

    let fails = ["/bin/sh", "-c", "echo made-up-token; exit 1"].map(str::to_owned);
    let failed = check(LoginSource::Command(fails.to_vec())).unwrap_err();
    assert_eq!(failed.reason, ErrorReason::Unavailable);
    assert!(!failed.message.contains("made-up-token"), "{failed:?}");
}

#[test]
fn an_idle_agent_is_stopped_when_its_chat_gets_a_policy() {
    let folders = Folders::new().with_sandbox();
    folders.install("acp_mock", &tries_files("/nothing"));
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    free_throwaway_chats(&mut client);
    let chat = client.start_chat();
    prompt(&mut client, chat, "look");
    finished_turns(&mut client, chat, 1);

    limit_throwaway_chats(&mut client, &isolated());

    client.follow_until(chat, |it| {
        let is_exit = |event| matches!(event, Event::AgentExited(_)).then_some(());
        it.pick(is_exit).len() == 1
    });
}

#[test]
fn an_idle_agent_is_replaced_only_if_it_lacks_what_its_machine_can_enforce() {
    let folders = Folders::new();
    folders.install("acp_mock", &agent(FINISHES));
    let enforces_all = ENFORCES_NOTHING
        .replace("\"Namespaces do not work here.\"", "null")
        .replace("\"Limits do not work here.\"", "null");
    folders.install(OPEN_SANDBOX, &enforces_all);
    folders.install("bwrap", "#!/bin/sh\n");
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let chat = client.start_chat();
    prompt(&mut client, chat, "work");
    finished_turns(&mut client, chat, 1);
    server.kill();

    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    prompt(&mut client, chat, "work");
    let transcript = finished_turns(&mut client, chat, 2);
    assert_eq!(agents_started(&transcript), 1);
    server.kill();
    let fails = enforces_all.replace("check-machine ]; then", "check-machine ]; then\n  exit 1");
    folders.install(OPEN_SANDBOX, &fails);

    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    prompt(&mut client, chat, "work");
    let transcript = finished_turns(&mut client, chat, 3);
    assert_eq!(agents_started(&transcript), 1);
    server.kill();
    folders.install(OPEN_SANDBOX, &enforces_all);

    let sandbox = folders.runtime().join("sandbox").join(chat.to_string());
    let file = sandbox.join("settings.json");
    let settings = fs::read_to_string(&file).unwrap();
    let mut settings: Value = serde_json::from_str(&settings).unwrap();
    let namespaces = settings.as_object_mut().unwrap().remove("bubblewrap");
    assert!(namespaces.unwrap().is_string());
    fs::write(&file, settings.to_string()).unwrap();

    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    prompt(&mut client, chat, "work");
    let transcript = finished_turns(&mut client, chat, 4);
    assert_eq!(agents_started(&transcript), 2);
}

#[test]
fn a_chat_without_a_sandbox_can_turn_web_search_off_and_on() {
    let folders = Folders::new();
    let script = agent(
        r#"answer '"messageId":"m1"'
      state '"running"'
      case $session in *'"WebSearch"'*) say "off;" ;; *) say "on;" ;; esac
      state '"idle","stopReason":"end_turn"'"#,
    );
    folders.install("claude-agent-acp", &script);
    let work = tempfile::tempdir().unwrap();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    let mut start = start_in(work.path());
    start.agent = Some(AgentChoice {
        harness: HarnessId::new("claude"),
        model: None,
    });
    start.limits.web_search = Some(false);
    let chat = start.chat;
    client.ask(Command::StartChat(start)).unwrap();
    prompt(&mut client, chat, "work");
    let transcript = finished_turns(&mut client, chat, 1);
    assert_eq!(transcript.spoken(), "off;");

    let limits = LimitChoices::default();
    client.ask(Command::SetLimits { chat, limits }).unwrap();
    prompt(&mut client, chat, "work");

    let transcript = finished_turns(&mut client, chat, 2);
    assert_eq!(transcript.spoken(), "off;on;");
}

#[test]
fn an_agent_whose_server_restarts_before_its_session_opens_gets_no_web_search() {
    let folders = Folders::new().with_sandbox();
    let says_its_session = agent(
        r#"answer '"messageId":"m1"'
      state '"running"'
      case $session in *'"WebSearch"'*) say "off;" ;; *) say "on;" ;; esac
      state '"idle","stopReason":"end_turn"'"#,
    );
    let waits = r#"*'"initialize"'*) [ -p go ] && read -r _ < go; answer"#;
    let script = says_its_session.replace(r#"*'"initialize"'*) answer"#, waits);
    folders.install("claude-agent-acp", &script);
    let work = tempfile::tempdir().unwrap();
    let go = work.path().join("go");
    assert!(Program::new("mkfifo").arg(&go).status().unwrap().success());
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let mut policy = isolated();
    policy.limits.web_search.value = false;
    limit_all_chats(&mut client, &policy);
    let mut start = start_in(work.path());
    start.agent = Some(AgentChoice {
        harness: HarnessId::new("claude"),
        model: None,
    });
    let chat = start.chat;
    client.ask(Command::StartChat(start)).unwrap();
    prompt(&mut client, chat, "work");
    let mut agent_waits = fs::OpenOptions::new().write(true).open(&go).unwrap();

    server.kill();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    agent_waits.write_all(b"go\n").unwrap();

    let transcript = finished_turns(&mut client, chat, 1);
    assert_eq!(transcript.spoken(), "off;");
    assert_eq!(agents_started(&transcript), 1);
}

#[test]
fn a_site_that_is_not_listed_waits_for_a_person_who_can_allow_it_for_the_chat() {
    let folders = Folders::new().with_sandbox();
    folders.install("acp_mock", &opens_a_site());
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);

    let (chat, request, message) = waiting_chat(&mut client);

    assert_eq!(message["method"], "session/request_permission");
    let title = message["params"]["title"].as_str().unwrap();
    assert!(title.contains("unlisted.invalid"), "{title}");
    let options = message["params"]["options"].as_array().unwrap().iter();
    let names: Vec<_> = options.map(|option| option["name"].clone()).collect();
    assert_eq!(names, ["Allow", "Allow for this chat", "Deny"]);
    client.wait_for_status(chat, Status::Waiting);
    answer(&mut client, chat, request, "reject");
    finished_turns(&mut client, chat, 1);

    prompt(&mut client, chat, "once more");
    let transcript = client.follow_until(chat, |it| asked_by_runtime(it).len() == 2);
    let (request, _) = asked_by_runtime(&transcript).remove(1);
    answer(&mut client, chat, request, "allow_for_chat");
    finished_turns(&mut client, chat, 2);
    server.stop();

    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    prompt(&mut client, chat, "and again");
    finished_turns(&mut client, chat, 3);
    let transcript = client.follow_until(chat, |it| it.spoken().matches(';').count() == 3);
    assert_eq!(
        asked_by_runtime(&transcript).len(),
        2,
        "a denied site is asked about again, and an allowed one is not"
    );
}

#[test]
fn allowing_all_of_a_server_is_no_answer_to_a_question_of_the_sandbox() {
    let folders = Folders::new().with_sandbox();
    folders.install("acp_mock", &opens_a_site());
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    let (chat, request, _) = waiting_chat(&mut client);

    answer(&mut client, chat, request, "allow_server_for_chat");
    finished_turns(&mut client, chat, 1);
    server.stop();

    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    prompt(&mut client, chat, "once more");
    let transcript = client.follow_until(chat, |it| asked_by_runtime(it).len() == 2);
    let (request, _) = asked_by_runtime(&transcript).remove(1);
    answer(&mut client, chat, request, "reject");
    finished_turns(&mut client, chat, 2);
}

#[test]
fn a_question_that_a_restarted_server_cannot_answer_is_withdrawn_and_denied() {
    let folders = Folders::new().with_sandbox();
    folders.install("acp_mock", &opens_a_site());
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    let (chat, _, message) = waiting_chat(&mut client);

    server.stop();
    let server = Server::start(&folders);

    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    finished_turns(&mut client, chat, 1);
    let transcript = client.follow_until(chat, |it| asked_by_runtime(it).len() == 2);
    let (_, withdrawn) = asked_by_runtime(&transcript).remove(1);
    assert_eq!(withdrawn["method"], "$/cancel_request");
    assert_eq!(withdrawn["params"]["requestId"], message["id"]);
    assert_eq!(agents_started(&transcript), 1);
}

#[test]
fn a_chat_can_choose_only_the_limits_its_policy_offers() {
    let folders = Folders::new().with_sandbox();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let chat = client.start_chat();
    let without_a_policy = set_limits(&mut client, chat, Internet::Listed);
    assert_eq!(without_a_policy, Err(ErrorReason::NotAllowed));
    limit_throwaway_chats(&mut client, &isolated());

    let refused = set_limits(&mut client, chat, Internet::Any);
    let allowed = set_limits(&mut client, chat, Internet::Listed);

    assert_eq!(refused, Err(ErrorReason::NotAllowed));
    assert_eq!(allowed, Ok(()));
    let chosen = |transcript: &Transcript| {
        transcript.pick(|event| match event {
            Event::LimitsChanged(changed) => Some(changed.limits.internet),
            _ => None,
        })
    };
    let transcript = client.follow_until(chat, |it| !chosen(it).is_empty());
    assert_eq!(chosen(&transcript), [Some(Internet::Listed)]);
}

#[test]
fn a_chat_with_a_policy_waits_on_a_machine_that_cannot_enforce_it() {
    waits(&Folders::new().without_sandbox(), "is missing");
    let folders = Folders::new().with_other_nono();
    waits(&folders, "has another version");
}

fn waits(folders: &Folders, why: &str) {
    let server = Server::start(folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    limit_throwaway_chats(&mut client, &isolated());
    let chat = client.start_chat();

    prompt(&mut client, chat, "hello");

    client.wait_for_status(chat, Status::Paused);
    let transcript = client.follow_until(chat, |it| !it.pick(paused).is_empty());
    let reasons = transcript.pick(paused);
    assert!(reasons[0].contains(why), "{reasons:?}");
    assert_eq!(agents_started(&transcript), 0);
}

#[test]
fn a_policy_is_enforced_by_the_nono_that_was_there_when_the_server_started() {
    let folders = Folders::new().with_nono_on_path();
    let outside = tempfile::tempdir().unwrap();
    let secret = outside.path().join("secret.txt");
    fs::write(&secret, "made up").unwrap();
    folders.install("acp_mock", &tries_files(secret.to_str().unwrap()));
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    let chat = client.start_chat();
    let runs = folders.plant("nono", ENFORCES_NOTHING);

    prompt(&mut client, chat, "look");

    let transcript = client.follow_until(chat, |it| it.spoken().contains("wrote;"));
    assert_eq!(transcript.spoken(), "closed;wrote;");
    assert!(!runs.exists());
}

#[test]
fn a_chat_without_a_folder_stays_isolated_when_its_machine_gets_a_network() {
    let folders = Folders::new().with_sandbox();
    let outside = tempfile::tempdir().unwrap();
    let secret = outside.path().join("secret.txt");
    fs::write(&secret, "made up").unwrap();
    folders.install("acp_mock", &tries_files(secret.to_str().unwrap()));
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    let chat = client.start_chat();
    prompt(&mut client, chat, "look");
    client.follow_until(chat, |it| it.spoken().contains("wrote;"));

    create_network(&mut client, "atlas");
    prompt(&mut client, chat, "look again");

    let transcript = client.follow_until(chat, |it| it.spoken().matches("wrote;").count() == 2);
    assert_eq!(transcript.spoken(), "closed;wrote;closed;wrote;");
    assert_eq!(starts_in_a_sandbox(&transcript), [true]);
}

#[test]
fn a_chat_without_a_folder_stays_isolated_when_its_machine_joins_a_network() {
    let at_atlas = Folders::new();
    let atlas = Server::start(&at_atlas);
    let mut on_atlas = atlas.connect();
    on_atlas.wait_at_most(WITHIN);
    create_network(&mut on_atlas, "home");
    let at_orion = Folders::new();
    let orion = Server::start(&at_orion);
    let mut on_orion = orion.connect();
    on_orion.wait_at_most(WITHIN);
    let chat = on_orion.start_chat();
    prompt(&mut on_orion, chat, "first");
    finished_turns(&mut on_orion, chat, 1);

    join(&mut on_atlas, &mut on_orion, "orion", Role::Worker);
    prompt(&mut on_orion, chat, "second");

    let transcript = finished_turns(&mut on_orion, chat, 2);
    assert!(starts_in_a_sandbox(&transcript).iter().all(|it| *it));
}

#[test]
fn a_chat_without_a_folder_waits_on_a_machine_without_a_sandbox_or_a_network() {
    let folders = Folders::new().without_sandbox();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    let chat = client.start_chat();

    prompt(&mut client, chat, "hello");

    client.wait_for_status(chat, Status::Paused);
    let transcript = client.follow_until(chat, |it| !it.pick(paused).is_empty());
    let reasons = transcript.pick(paused);
    assert!(
        reasons[0].contains("Install Mycelium Runtime again"),
        "{reasons:?}"
    );
    assert_eq!(agents_started(&transcript), 0);
}

/// Stands in for OpenCode 1. Its export says whether it could read `secret`, and
/// the agent says what was imported.
fn opencode(secret: &str) -> String {
    r#"#!/bin/sh
kept="$XDG_DATA_HOME/opencode/kept"
answer() { printf '{"jsonrpc":"2.0","id":"%s","result":{%s}}\n' "$id" "$1"; }
case "$1" in
  --version) echo 1.0.0; exit ;;
  session) exit ;;
  export)
    if /bin/cat 'SECRET' > /dev/null 2>&1; then seen=read; else seen=closed; fi
    if echo mine > own.txt; then seen="$seen,wrote"; fi
    printf '{"info":{"id":"%s"},"seen":"%s;"}' "$2" "$seen"
    exit ;;
  import) /bin/cat "$2" > "$kept"; echo "Imported session"; exit ;;
esac
while read -r line; do
  id=${line#*'"id":"'}
  id=${id%%'"'*}
  case $line in
    *'"initialize"'*) answer '"protocolVersion":1' ;;
    *'"session/new"'* | *'"session/resume"'*) answer '"sessionId":"s1"' ;;
    *'"session/prompt"'*)
      seen="nothing;"
      if [ -e "$kept" ]; then
        read -r seen < "$kept"
        seen=${seen#*'"seen":"'}
        seen=${seen%%'"'*}
      fi
      printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"%s"}}}}\n' "$seen"
      answer '"stopReason":"end_turn"' ;;
  esac
done
"#
    .replace("SECRET", secret)
}

#[test]
fn the_session_of_a_chat_with_a_policy_is_copied_in_a_sandbox_too() {
    let outside = tempfile::tempdir().unwrap();
    let secret = outside.path().join("secret.txt");
    fs::write(&secret, "made up").unwrap();
    let [here, there] = [(), ()].map(|()| {
        let folders = Folders::new().with_sandbox();
        folders.install("opencode", &opencode(secret.to_str().unwrap()));
        folders
    });
    let [atlas, orion] = [&here, &there].map(Server::start);
    let [mut atlas, mut orion] = [&atlas, &orion].map(Server::connect);
    create_network(&mut atlas, "atlas");
    let orion_id = join(&mut atlas, &mut orion, "orion", Role::Worker);
    let chat = ChatId::generate();
    let start = StartChat {
        agent: Some(AgentChoice {
            harness: HarnessId::new("opencode"),
            model: None,
        }),
        chat,
        group: None,
        folder: ChatFolder::Throwaway,
        tags: Default::default(),
        route: None,
        limits: Default::default(),
        place: Default::default(),
        inputs: Default::default(),
    };
    atlas.ask(Command::StartChat(start)).unwrap();
    prompt(&mut atlas, chat, "work");
    let first = finished_turns(&mut atlas, chat, 1);
    assert_eq!(first.spoken(), "nothing;");

    let to = Some(orion_id.clone());
    atlas.ask(Command::MoveChat { chat, to }).unwrap();
    wait_until(
        || orion.list(Default::default()),
        |chats| chats.contains(&chat),
    );
    moved(&mut orion, chat, &orion_id, 1);
    prompt(&mut orion, chat, "go on");

    let transcript = moved(&mut orion, chat, &orion_id, 2);
    assert_eq!(transcript.spoken(), "nothing;closed;");
    assert_eq!(starts_in_a_sandbox(&transcript), [true, true]);
    let origins = transcript.pick(|event| match event {
        Event::SessionReady(ready) => Some(ready.origin),
        _ => None,
    });
    assert_eq!(origins, [SessionOrigin::New, SessionOrigin::Resumed]);
}

#[test]
fn the_session_of_a_chat_is_not_read_in_a_folder_that_was_replaced_by_a_link() {
    let folders = Folders::new();
    folders.install("opencode", &opencode("/nothing"));
    let around = tempfile::tempdir().unwrap();
    let around = around.path().canonicalize().unwrap();
    let [work, private] = ["work", "private"].map(|name| around.join(name));
    for folder in [&work, &private] {
        fs::create_dir(folder).unwrap();
    }

    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let mut policy = isolated();
    limit_all_chats(&mut client, &policy);
    let mut start = start_in(&work);
    start.agent = Some(AgentChoice {
        harness: HarnessId::new("opencode"),
        model: None,
    });
    let chat = start.chat;
    client.ask(Command::StartChat(start)).unwrap();
    prompt(&mut client, chat, "work");
    finished_turns(&mut client, chat, 1);

    fs::rename(&work, around.join("moved away")).unwrap();
    symlink(&private, &work).unwrap();
    policy.limits.web_search.value = false;
    limit_all_chats(&mut client, &policy);
    client.follow_until(chat, |it| {
        let is_exit = |event| matches!(event, Event::AgentExited(_)).then_some(());
        !it.pick(is_exit).is_empty()
    });
    prompt(&mut client, chat, "go on");
    client.follow_until(chat, |it| !it.pick(paused).is_empty());

    assert_eq!(fs::read_dir(&private).unwrap().count(), 0);
}

/// Two machines that enforce policies. The chats of `orion` are copied to `atlas`.
fn two_machines() -> [Folders; 2] {
    [(), ()].map(|()| {
        let folders = Folders::new().with_sandbox();
        folders.install("acp_mock", &tries_files("/nothing"));
        folders
    })
}

fn folder_of(chat: ChatId, folders: &Folders) -> PathBuf {
    folders.data().join("folders").join(chat.to_string())
}

#[test]
fn a_chat_with_a_policy_gets_a_deleted_worktree_back_from_its_copy() {
    a_deleted_worktree_comes_back(two_machines(), |client, project| {
        let mut policy = isolated();
        let used = [(project.to_str().unwrap().to_owned(), FolderUse::Read)];
        policy.limits.extra_folders.value = used.into();
        limit_all_chats(client, &policy);
    });
}

#[test]
fn a_chat_with_a_policy_takes_its_repository_along_when_it_moves() {
    let [at_atlas, at_orion] = two_machines();
    let [atlas, orion] = [&at_atlas, &at_orion].map(Server::start);
    let [mut atlas, mut orion] = [&atlas, &orion].map(Server::connect);
    create_network(&mut atlas, "atlas");
    let atlas_id = atlas.machines()[0].machine.clone();
    join(&mut atlas, &mut orion, "orion", Role::Worker);
    let chat = orion.start_chat();
    prompt(&mut orion, chat, "work");
    let first = finished_turns(&mut orion, chat, 1);
    assert_eq!(starts_in_a_sandbox(&first), [true]);
    let here = folder_of(chat, &at_orion);
    git(&here, &["init", "-q", "-b", "main"]);
    fs::write(here.join("notes.txt"), "committed").unwrap();
    git(&here, &["add", "notes.txt"]);
    git(&here, &["commit", "-q", "-m", "Notes"]);
    let commit = git(&here, &["rev-parse", "HEAD"]);
    fs::write(here.join("notes.txt"), "not committed").unwrap();

    let to = Some(atlas_id.clone());
    orion.ask(Command::MoveChat { chat, to }).unwrap();
    moved(&mut atlas, chat, &atlas_id, 1);

    let there = folder_of(chat, &at_atlas);
    assert_eq!(git(&there, &["rev-parse", "HEAD"]), commit);
    let notes = fs::read_to_string(there.join("notes.txt")).unwrap();
    assert_eq!(notes, "not committed");
}

#[test]
fn a_chat_with_a_policy_gets_nothing_from_the_copies_of_another_chat() {
    let [at_atlas, at_orion] = two_machines();
    let [atlas, orion] = [&at_atlas, &at_orion].map(Server::start);
    let [mut atlas, mut orion] = [&atlas, &orion].map(Server::connect);
    create_network(&mut atlas, "atlas");
    let atlas_id = atlas.machines()[0].machine.clone();
    join(&mut atlas, &mut orion, "orion", Role::Worker);
    let [others, chat] = [(), ()].map(|()| {
        let chat = orion.start_chat();
        prompt(&mut orion, chat, "work");
        finished_turns(&mut orion, chat, 1);
        chat
    });
    let store = at_orion.data().join("copies").join(others.to_string());
    let its_copy = store.join("refs/runtime/copy");
    wait_until(|| its_copy.exists(), |exists| *exists);

    let own = folder_of(chat, &at_orion).join(".git");
    fs::create_dir_all(own.join("objects/info")).unwrap();
    fs::create_dir_all(own.join("refs/heads")).unwrap();
    fs::write(own.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    let objects = format!("{}\n", store.join("objects").display());
    fs::write(own.join("objects/info/alternates"), objects).unwrap();
    symlink(&its_copy, own.join("refs/heads/main")).unwrap();

    let to = Some(atlas_id);
    let answer = orion.ask(Command::MoveChat { chat, to });

    let refused = answer.unwrap_err();
    assert!(refused.message.contains("cannot be copied"), "{refused:?}");
    let copy = Copies::new(
        at_atlas.data().join("copies").join(chat.to_string()),
        at_atlas.data(),
    );
    let there = copy.newest_described().unwrap();
    let repository = there.and_then(|(_, described)| described.repository);
    assert_eq!(repository.and_then(|it| it.commit), None);
}

#[test]
fn a_commit_that_an_agent_planted_does_not_bring_another_chats_files_along() {
    let [at_atlas, at_orion] = two_machines();
    let [atlas, orion] = [&at_atlas, &at_orion].map(Server::start);
    let [mut atlas, mut orion] = [&atlas, &orion].map(Server::connect);
    create_network(&mut atlas, "atlas");
    let atlas_id = atlas.machines()[0].machine.clone();
    join(&mut atlas, &mut orion, "orion", Role::Worker);
    let [others, own] = [(), ()].map(|()| {
        let chat = orion.start_chat();
        prompt(&mut orion, chat, "work");
        finished_turns(&mut orion, chat, 1);
        let folder = folder_of(chat, &at_orion);
        git(&folder, &["init", "-q", "-b", "main"]);
        fs::write(folder.join("notes.txt"), chat.to_string()).unwrap();
        git(&folder, &["add", "notes.txt"]);
        git(&folder, &["commit", "-q", "-m", "Notes"]);
        (chat, folder)
    });
    let secret = git(&others.1, &["rev-parse", "HEAD"]);
    let (chat, folder) = own;
    let objects = format!("{}\n", others.1.join(".git/objects").display());
    fs::write(folder.join(".git/objects/info/alternates"), objects).unwrap();
    let plant = ["commit-tree", "HEAD^{tree}", "-p", &secret, "-m", "Planted"];
    let planted = git(&folder, &plant);
    git(&folder, &["update-ref", "refs/heads/main", &planted]);

    let to = Some(atlas_id);
    let answer = orion.ask(Command::MoveChat { chat, to });

    let refused = answer.unwrap_err();
    assert!(refused.message.contains("cannot be copied"), "{refused:?}");
    let store = at_atlas.data().join("copies").join(chat.to_string());
    let mut looking = Program::new("git");
    looking.arg("--git-dir").arg(store);
    let found = looking.args(["cat-file", "-e", &secret]).output().unwrap();
    assert!(!found.status.success());
}
