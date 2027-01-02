#![allow(clippy::unwrap_used)]

#[allow(dead_code)]
#[path = "../../runtime_notify/tests/bus/mod.rs"]
mod bus;
mod server;

use std::{
    collections::BTreeSet,
    fs::{self, DirBuilder, File, OpenOptions, Permissions},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::{Command as Program, Stdio},
    time::{Duration, Instant},
};

use runtime_harness::harness::Harness;
use runtime_protocol::{
    account::{AccountStatus, ChoiceState, Login, LoginState, LoginStatus, SignInEvent},
    command::{Command, ErrorReason, FromServer, HarnessState, Reply, StartChat},
    id::{AccountId, ChatId, HarnessId, MachineId, ModelId, PromptId, RouteId, Tag},
    log::{
        AcpSide, AgentChoice, AgentStarting, ChatFolder, ChatPaused, Event, ExitCause, MoveReason,
        SessionOrigin, Status, TurnOutcome, WithdrawnBy,
    },
    mcp::Secret,
    raw::RawJson,
    settings::{
        Account, AccountKind, Handover, Machine, Percent, Role, Route, RouteChoice, RouteStep,
        SettingId, SummaryBy,
    },
};
use rustix::fs::OFlags;
use serde_json::json;

use crate::bus::PrivateBus;
use crate::server::{
    Client, Folders, Server, Transcript,
    agent::{FINISHES, agent},
    network::{
        WITHIN, are_online, change, create_network, join, machine_settings, no_group, prompt,
        prompt_is_taken, reason, restart_with_stored, settings, wait_for_news, wait_until,
    },
    policy::{free_throwaway_chats, isolated, limit_throwaway_chats},
};

const USED_UP_HALFWAY: &str = r#"answer '"messageId":"m1"'
      state '"running"'
      say "half"
      state '"idle","stopReason":"error","error":{"code":-32003,"message":"Limit reached"}'"#;

const WORKS_FOR_EVER: &str = r#"answer '"messageId":"m1"'
      state '"running"'"#;

/// Works until it is told to stop.
const WORKS_UNTIL_STOPPED: &str = r#"answer '"messageId":"m1"'
      state '"running"' ;;
    *'"session/cancel"'*)
      state '"idle","stopReason":"cancelled"'"#;

/// Its account is nearly full after the first step, and it would work for ever.
const NEARLY_FULL_AFTER_A_STEP: &str = r#"answer '"messageId":"m1"'
      state '"running"'
      printf '{"jsonrpc":"2.0","method":"quota/status_update","params":{"pools":[{"poolId":"plan","meters":[{"meterId":"week","status":"ok","usedPercent":99.2}]}]}}\n'
      update '"sessionUpdate":"tool_call_update","toolCallId":"t1","title":"Look","status":"completed"'"#;

/// Ends the turn of `NEARLY_FULL_AFTER_A_STEP` when it is told to. `SUMS_UP` is what it
/// does when it is asked for a summary.
fn nearly_full_agent(sums_up: &str) -> String {
    let asked = format!(
        "case $line in *'takes over this chat'*)\n      {sums_up}\n      continue ;;\n      esac\n      "
    );
    let cancelled = r#" ;;
    *'"session/cancel"'*)
      state '"idle","stopReason":"cancelled"'"#;
    agent(&format!("{asked}{NEARLY_FULL_AFTER_A_STEP}{cancelled}"))
}

/// Like `NEARLY_FULL_AFTER_A_STEP`, but it finishes once the test lets it.
const NEARLY_FULL_THEN_FINISHES: &str = r#"answer '"messageId":"m1"'
      state '"running"'
      printf '{"jsonrpc":"2.0","method":"quota/status_update","params":{"pools":[{"poolId":"plan","meters":[{"meterId":"week","status":"ok","usedPercent":99.2}]}]}}\n'
      update '"sessionUpdate":"tool_call_update","toolCallId":"t1","title":"Look","status":"completed"'
      while [ ! -e "$HOME/go" ]; do /bin/sleep 0.05; done
      say "done"
      state '"idle","stopReason":"end_turn"'"#;

/// Its context is nearly full after a step that it takes once the test lets it. It then
/// goes on until the test ends it, and says so if it is cut short.
const FULL_AFTER_A_STEP: &str = r#"answer '"messageId":"m1"'
      state '"running"'
      while [ ! -e "$HOME/go" ]; do /bin/sleep 0.05; done
      update '"sessionUpdate":"usage_update","used":96000,"size":100000'
      update '"sessionUpdate":"tool_call_update","toolCallId":"t1","title":"Look","status":"completed"'
      (
        while [ ! -e "$HOME/end" ]; do /bin/sleep 0.05; done
        say "done"
        state '"idle","stopReason":"end_turn"'
      ) & ;;
    *'"session/cancel"'*)
      say "cut short"
      state '"idle","stopReason":"cancelled"'"#;

const DELETED_ROUTE: &str = "This chat's route was deleted. Choose another route to continue.";
const NO_ROUTES: &str = "There are no routes yet. Set one up in Runtime settings to continue.";
const LOST_ROUTE: &str =
    "This chat's group can no longer use its route. Choose another route to continue.";

/// It takes no step after which its chat could move to another account.
const NEARLY_FULL_UNTIL_TOLD: &str = r#"answer '"messageId":"m1"'
      state '"running"'
      printf '{"jsonrpc":"2.0","method":"quota/status_update","params":{"pools":[{"poolId":"plan","meters":[{"meterId":"week","status":"ok","usedPercent":99.2}]}]}}\n'
      while [ ! -e "$HOME/go" ]; do /bin/sleep 0.05; done
      state '"idle","stopReason":"end_turn"'"#;

const USES_SIXTY_PERCENT: &str = r#"answer '"messageId":"m1"'
      state '"running"'
      printf '{"jsonrpc":"2.0","method":"quota/status_update","params":{"pools":[{"poolId":"plan","meters":[{"meterId":"week","status":"ok","usedPercent":60}]}]}}\n'
      state '"idle","stopReason":"end_turn"'"#;

/// Names the login it uses and the turns that its session has there.
const NAMES_ITS_LOGIN: &str = r#"answer '"messageId":"m1"'
      state '"running"'
      sessions="$login/sessions/2026/12/28"
      /bin/mkdir -p "$sessions"
      file="$sessions/rollout-2026-12-28T09-00-00-s1.jsonl"
      echo turn >> "$file"
      say "${login##*/}:$(/usr/bin/wc -l < "$file");"
      state '"idle","stopReason":"end_turn"'"#;

/// What Codex keeps about a login, in its own format.
const CODEX_LOGIN: &str = r#"{"tokens":{"id_token":"made-up-id","access_token":"made-up-access","refresh_token":"made-up-refresh","account_id":"made-up-account"},"last_refresh":"2099-01-01T09:00:00Z"}"#;

/// Like `agent_that_signs_out`, but signing in takes a code from the person.
fn agent_that_asks_for_a_code() -> String {
    let at_once = "echo '{\"tokens\"";
    let with_code = r#"echo "Open https://example.com/device"
  read -r code
  [ "$code" = "made-up-code" ] || exit 1
  echo '{"tokens""#;
    agent_that_signs_out().replacen(at_once, with_code, 1)
}

/// Like `agent_with_logins`, and it can sign out.
fn agent_that_signs_out() -> String {
    let signs_out = r#"#!/bin/sh
if [ "$1 $2" = "cli logout" ]; then
  /bin/rm -f "$CODEX_HOME/auth.json"
  exit
fi"#;
    agent_with_logins().replacen("#!/bin/sh", signs_out, 1)
}

/// A Codex that is signed in wherever its folder holds a file called `auth.json`, which
/// it makes when it is told to sign in.
fn agent_with_logins() -> String {
    let ready = r#"answer '"sessionId":"s1",'"$options" ;;"#;
    let ready_if_signed_in = r#"login=${CODEX_HOME:-$HOME/.codex}
      if [ -e "$login/auth.json" ]; then
        answer '"sessionId":"s1",'"$options"
      else
        printf '{"jsonrpc":"2.0","id":"%s","error":{"code":-32000,"message":"Sign in"}}\n' "$id"
      fi ;;"#;
    let signs_in = format!(
        "#!/bin/sh\nif [ \"$1 $2\" = \"cli login\" ]; then\n  echo '{CODEX_LOGIN}' > \"$CODEX_HOME/auth.json\"\n  exit\nfi"
    );
    let agent = agent(NAMES_ITS_LOGIN).replace(ready, ready_if_signed_in);
    agent.replacen("#!/bin/sh", &signs_in, 1)
}

/// It lists a model, but does not offer it to a chat.
fn agent_that_refuses_its_model() -> String {
    let opens = r#"*'"session/new"'* |"#;
    let refuses = format!(
        r#"*'"session/new"'*"/folders/"*)
      options=$(echo "$options" | /bin/sed 's/large/small/g')
      answer '"sessionId":"s1",'"$options" ;;
    {opens}"#
    );
    agent(FINISHES).replacen(opens, &refuses, 1)
}

/// A Codex whose login for chats with a policy offers another model than its other one.
fn agent_with_two_lists() -> String {
    let next = "while read -r line; do";
    let changes_list = format!(
        "case $CODEX_HOME in *-sandboxed)\n  options=$(echo \"$options\" | /bin/sed 's/large/small/g') ;;\nesac\n{next}"
    );
    agent(FINISHES).replacen(next, &changes_list, 1)
}

fn sign_in(login: &Path) {
    let mut private = DirBuilder::new();
    private.recursive(true).mode(0o700).create(login).unwrap();
    fs::write(login.join("auth.json"), CODEX_LOGIN).unwrap();
}

fn codex_hides_its_login() -> bool {
    Harness::Codex.can_hide_login()
}

/// The folder that holds the login of a Codex account for chats with a policy.
fn sandboxed_login(account: AccountId) -> String {
    let hidden = if codex_hides_its_login() {
        "-hidden"
    } else {
        ""
    };
    format!("{account}{hidden}-sandboxed")
}

/// The folder that the Codex of a chat with a policy uses.
fn folder_in_sandbox(account: AccountId) -> String {
    if codex_hides_its_login() {
        "codex-sandboxed".to_owned()
    } else {
        sandboxed_login(account)
    }
}

fn choice(harness: &str, account: AccountId) -> RouteChoice {
    RouteChoice {
        harness: HarnessId::new(harness),
        model: ModelId::new("large"),
        account,
        effort: None,
    }
}

fn add_account(client: &mut Client, harness: &str) -> AccountId {
    add_account_as(client, harness, AccountId::generate())
}

fn add_account_as(client: &mut Client, harness: &str, account: AccountId) -> AccountId {
    let kind = AccountKind::Subscription {
        harness: HarnessId::new(harness),
    };
    let name = format!("Login of {harness}");
    change(
        client,
        SettingId::Account(account),
        &Account {
            name,
            kind,
            monthly_limit: None,
        },
    )
    .unwrap();
    account
}

/// Gives No Group a route that tries the login of each harness in turn.
fn route_through(client: &mut Client, harnesses: &[&str]) -> Vec<AccountId> {
    let mut accounts = Vec::new();
    let mut steps = Vec::new();
    for harness in harnesses {
        let account = add_account(client, harness);
        steps.push(RouteStep {
            choices: vec![choice(harness, account)],
        });
        accounts.push(account);
    }

    use_route(client, steps);
    accounts
}

/// The only route of No Group.
fn use_route(client: &mut Client, steps: Vec<RouteStep>) {
    let id = RouteId::generate();
    let route = Route {
        name: "Everyday".to_owned(),
        steps,
    };
    change(client, SettingId::Route(id), &route).unwrap();
    let mut group = no_group(client);
    group.routes.insert(id);
    group.default_route = Some(id);
    change(client, SettingId::Group(None), &group).unwrap();
}

/// Adds a last step to the only route.
fn add_step(client: &mut Client, harness: &str) -> AccountId {
    let account = add_account(client, harness);
    let settings = settings(client).into_iter();
    let mut routes = settings.filter(|(id, _)| matches!(id, SettingId::Route(_)));
    let (id, route) = routes.next().unwrap();
    let mut route: Route = route.read().unwrap();
    route.steps.push(RouteStep {
        choices: vec![choice(harness, account)],
    });
    change(client, id, &route).unwrap();
    account
}

/// Another route of No Group, with one step.
fn add_route(client: &mut Client, harness: &str) -> (RouteId, AccountId) {
    let account = add_account(client, harness);
    let id = RouteId::generate();
    let route = Route {
        name: "Another".to_owned(),
        steps: vec![RouteStep {
            choices: vec![choice(harness, account)],
        }],
    };
    change(client, SettingId::Route(id), &route).unwrap();
    let mut group = no_group(client);
    group.routes.insert(id);
    change(client, SettingId::Group(None), &group).unwrap();
    (id, account)
}

fn set_route(chat: ChatId, route: RouteId) -> Command {
    Command::SetRoute {
        chat,
        route: Some(route),
        agent: None,
    }
}

/// Takes the default route from No Group as the app does, which makes the next one the
/// default, and deletes it if `is_deleted`.
fn remove_default_route(client: &mut Client, is_deleted: bool) {
    let mut group = no_group(client);
    let route = group.default_route.unwrap();
    group.routes.remove(&route);
    group.default_route = group.routes.first().copied();
    let mut changes = vec![(SettingId::Group(None), Some(RawJson::of(&group).unwrap()))];
    if is_deleted {
        changes.push((SettingId::Route(route), None));
    }

    client
        .ask(Command::ChangeSettings {
            changes,
            based_on: Vec::new(),
        })
        .unwrap();
}

fn starts(transcript: &Transcript) -> Vec<AgentStarting> {
    transcript.pick(|event| match event {
        Event::AgentStarting(starting) => Some(starting),
        _ => None,
    })
}

fn pauses(transcript: &Transcript) -> Vec<ChatPaused> {
    transcript.pick(|event| match event {
        Event::ChatPaused(paused) => Some(paused),
        _ => None,
    })
}

fn exits(transcript: &Transcript) -> Vec<ExitCause> {
    transcript.pick(|event| match event {
        Event::AgentExited(exited) => Some(exited.cause),
        _ => None,
    })
}

fn summaries(transcript: &Transcript) -> Vec<String> {
    transcript.pick(|event| match event {
        Event::SummaryWritten(written) => Some(written.text),
        _ => None,
    })
}

/// The last message that gave an agent something to do.
fn last_prompt(transcript: &Transcript) -> String {
    let sent = transcript.pick(|event| match event {
        Event::AcpMessage(it) if it.from == AcpSide::Client => Some(it.message.as_str().to_owned()),
        _ => None,
    });
    let mut prompts = sent.into_iter().filter(|it| it.contains("session/prompt"));
    prompts.next_back().unwrap()
}

fn ended_turns(transcript: &Transcript) -> usize {
    let ended = transcript.pick(|event| matches!(event, Event::TurnEnded(_)).then_some(()));
    ended.len()
}

/// What each turn says that it used.
fn used_by_turns(transcript: &Transcript) -> Vec<Option<u64>> {
    transcript.pick(|event| match event {
        Event::TurnEnded(ended) => Some(ended.tokens),
        _ => None,
    })
}

/// The prompts that each agent accepted, one list for each start.
fn accepted_by_each_agent(transcript: &Transcript) -> Vec<Vec<PromptId>> {
    let mut accepted = Vec::new();
    for event in transcript.events() {
        match event {
            Event::AgentStarting(_) => accepted.push(Vec::new()),
            Event::PromptAccepted(prompt) => accepted.last_mut().unwrap().push(prompt.prompt),
            _ => {}
        }
    }

    accepted
}

fn chat_with(harness: &str) -> StartChat {
    StartChat {
        chat: ChatId::generate(),
        group: None,
        folder: ChatFolder::Throwaway,
        tags: BTreeSet::new(),
        route: None,
        agent: Some(AgentChoice {
            harness: HarnessId::new(harness),
            model: None,
        }),
        limits: Default::default(),
        place: Default::default(),
        inputs: Default::default(),
        repository: None,
    }
}

fn accounts(client: &mut Client) -> Vec<AccountStatus> {
    match client.ask(Command::ListAccounts).unwrap() {
        Reply::Accounts(accounts) => accounts,
        reply => panic!("expected accounts, got {reply:?}"),
    }
}

fn logins_of(accounts: &[AccountStatus], account: AccountId) -> &[LoginStatus] {
    let found = accounts.iter().find(|it| it.account == account);
    found.map_or(&[], |found| &found.logins)
}

/// The states of the choices of the only route.
fn choices(client: &mut Client) -> Vec<ChoiceState> {
    match client.ask(Command::ListRoutes).unwrap() {
        Reply::Routes(routes) => {
            let choices = routes.into_iter().flat_map(|route| route.choices);
            choices.map(|it| it.state).collect()
        }
        reply => panic!("expected routes, got {reply:?}"),
    }
}

/// Returns once the machine knows where in the network the agent can run.
fn wait_until_it_can_run(client: &mut Client, harness: &str) {
    let start = chat_with(harness);
    let chat = start.chat;
    client.ask(Command::StartChat(start)).unwrap();
    send(client, chat, "work");
    client.follow_until(chat, |it| !starts(it).is_empty());
}

/// A chat in a folder that has a pipe in place of a list that Git reads, so that it
/// cannot be copied.
fn start_chat_that_cannot_move(client: &mut Client, folder: &Path) -> ChatId {
    let mut make_pipe = Program::new("mkfifo");
    make_pipe.arg(folder.join(".gitignore"));
    assert!(make_pipe.status().unwrap().success());
    let start = StartChat {
        folder: ChatFolder::Chosen(folder.to_str().unwrap().to_owned()),
        agent: None,
        ..chat_with("mock")
    };
    let chat = start.chat;
    client.ask(Command::StartChat(start)).unwrap();
    chat
}

fn send(client: &mut Client, chat: ChatId, text: &str) -> PromptId {
    let id = PromptId::generate();
    client.ask(Server::prompt(chat, id, text)).unwrap();
    id
}

const NEVER_ANSWERS: &str = "#!/bin/sh\nexec /bin/sleep 1000\n";

/// Has another program use the logins of an account, for chats with and without a policy, as long as the files are open.
fn use_login(folders: &Folders, account: AccountId) -> [File; 2] {
    let logins = folders.data().join("logins");
    let mut private = DirBuilder::new();
    private.recursive(true).mode(0o700).create(&logins).unwrap();
    ["", "-hidden-sandboxed"].map(|kind| {
        let lock = File::create(logins.join(format!("{account}{kind}.lock"))).unwrap();
        lock.lock().unwrap();
        lock
    })
}

#[test]
fn a_chat_starts_at_once_while_a_later_agent_of_its_route_never_answers() {
    let folders = Folders::new();
    folders.install("acp_mock", &agent(FINISHES));
    folders.install("codex-acp", NEVER_ANSWERS);
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(Duration::from_secs(20));
    create_network(&mut client, "atlas");
    route_through(&mut client, &["mock", "codex"]);
    let chat = client.start_chat_on_route();

    send(&mut client, chat, "work");
    let transcript = client.follow_until(chat, |it| ended_turns(it) == 1);

    assert_eq!(transcript.spoken(), "done");
    assert_eq!(pauses(&transcript), []);
}

#[test]
fn a_chat_starts_at_once_while_another_program_uses_a_later_login_of_its_route() {
    let folders = Folders::new();
    folders.install("acp_mock", &agent(FINISHES));
    folders.install("codex-acp", &agent(FINISHES));
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(Duration::from_secs(20));
    create_network(&mut client, "atlas");
    let used = AccountId::generate();
    let _lock = use_login(&folders, used);
    add_account_as(&mut client, "codex", used);
    let free = add_account(&mut client, "mock");
    let steps = [choice("mock", free), choice("codex", used)];
    let steps = steps.map(|choice| RouteStep {
        choices: vec![choice],
    });
    use_route(&mut client, steps.into());
    let chat = client.start_chat_on_route();

    send(&mut client, chat, "work");
    let transcript = client.follow_until(chat, |it| ended_turns(it) == 1);

    assert_eq!(transcript.spoken(), "done");
    assert_eq!(pauses(&transcript), []);
}

#[test]
fn an_agent_that_is_added_while_another_is_checked_can_be_used_at_once() {
    let folders = Folders::new();
    folders.install("acp_mock", &agent(FINISHES));
    let never_answers = "#!/bin/sh\n: > \"$HOME/asked\"\nexec /bin/sleep 1000\n";
    folders.install("codex-acp", never_answers);
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(Duration::from_secs(20));
    create_network(&mut client, "atlas");
    let slow = add_account(&mut client, "codex");
    wait_until(|| folders.home().join("asked").exists(), |it| *it);
    let added = add_account(&mut client, "mock");
    let steps = [choice("mock", added), choice("codex", slow)];
    let steps = steps.map(|choice| RouteStep {
        choices: vec![choice],
    });
    use_route(&mut client, steps.into());
    let chat = client.start_chat_on_route();

    send(&mut client, chat, "work");
    let transcript = client.follow_until(chat, |it| ended_turns(it) == 1);

    assert_eq!(transcript.spoken(), "done");
}

#[test]
fn a_chat_says_that_it_waits_for_a_check_and_goes_on_with_the_next_agent() {
    let folders = Folders::new();
    folders.install("codex-acp", NEVER_ANSWERS);
    folders.install("acp_mock", &agent(FINISHES));
    let (server, log) = Server::start_with_log(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let accounts = route_through(&mut client, &["codex", "mock"]);
    let chat = client.start_chat_on_route();

    send(&mut client, chat, "work");
    let reason = client.wait_for_reason(chat);

    assert!(reason.contains("is checking an agent or login"), "{reason}");
    client.wait_until_nothing_waits();
    let transcript = client.follow_until(chat, |it| ended_turns(it) == 1);
    let used: Vec<_> = starts(&transcript).iter().map(|it| it.account).collect();
    assert_eq!(used, [Some(accounts[1])]);
    let logged = fs::read_to_string(log).unwrap();
    let waits = format!("Chat {chat} has a message that waits: an agent or login of its route");
    assert_eq!(logged.matches(&waits).count(), 1, "{logged}");
}

#[test]
fn a_chat_whose_only_login_cannot_be_checked_says_why_and_starts_once_it_can() {
    let folders = Folders::new();
    folders.install("codex-acp", &agent(FINISHES));
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(Duration::from_secs(120));
    create_network(&mut client, "atlas");
    let used = AccountId::generate();
    let lock = use_login(&folders, used);
    add_account_as(&mut client, "codex", used);
    let step = RouteStep {
        choices: vec![choice("codex", used)],
    };
    use_route(&mut client, vec![step]);
    let chat = client.start_chat_on_route();

    send(&mut client, chat, "work");
    let transcript = client.follow_until(chat, |it| !pauses(it).is_empty());

    let detail = &pauses(&transcript)[0].detail;
    let expected = "Another program has been using this login for 25 seconds";
    assert!(detail.contains(expected), "{detail}");
    drop(lock);
    client.follow_until(chat, |it| ended_turns(it) == 1);
}

#[test]
fn a_chat_whose_agent_never_starts_is_paused_in_the_end_and_says_why() {
    let folders = Folders::new();
    folders.install("acp_mock", &agent(FINISHES));
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(Duration::from_secs(120));
    let chat = client.start_chat();
    let agents = folders.data().join("agents");
    fs::create_dir_all(&agents).unwrap();
    let in_the_way = agents.join(chat.to_string());
    fs::write(&in_the_way, "").unwrap();

    send(&mut client, chat, "work");
    let transcript = client.follow_until(chat, |it| !pauses(it).is_empty());

    let detail = &pauses(&transcript)[0].detail;
    assert!(detail.contains("Send any message to try again"), "{detail}");
    fs::remove_file(in_the_way).unwrap();
    send(&mut client, chat, "go on");
    client.follow_until(chat, |it| ended_turns(it) == 2);
}

/// It fails at its first start, once the test lets it. With `loses` in a prompt it ends without a word, and with any
/// other it finishes.
fn agent_that_fails_once() -> String {
    let start = "#!/bin/sh\nif [ ! -e \"$HOME/failed\" ]; then\n  while [ ! -e \"$HOME/go\" ]; do /bin/sleep 0.05; done\n  : > \"$HOME/failed\"\n  exit 3\nfi";
    let on_prompt = format!(
        r#"case $line in *loses*)
        echo lost >> "$HOME/lost"
        exit 3 ;;
      esac
      {FINISHES}"#
    );
    agent(&on_prompt).replacen("#!/bin/sh", start, 1)
}

#[test]
fn messages_run_in_order_after_a_start_that_failed_once() {
    let folders = Folders::new();
    folders.install("acp_mock", &agent_that_fails_once());
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    let chat = client.start_chat();
    let messages = ["work", "go on"].map(|text| send(&mut client, chat, text));

    fs::write(folders.home().join("go"), "").unwrap();
    let transcript = client.follow_until(chat, |it| ended_turns(it) == 2);

    let accepted = accepted_by_each_agent(&transcript);
    assert_eq!(accepted, [vec![], messages.to_vec()]);
    assert_eq!(exits(&transcript), [ExitCause::Crashed]);
    assert_eq!(pauses(&transcript), []);
}

#[test]
fn a_message_that_its_agent_may_have_is_not_sent_again_by_itself() {
    let folders = Folders::new();
    folders.install("acp_mock", &agent_that_fails_once());
    fs::write(folders.home().join("failed"), "").unwrap();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    let chat = client.start_chat();
    send(&mut client, chat, "loses");
    client.follow_until(chat, |it| exits(it) == [ExitCause::Crashed]);

    fs::remove_file(folders.home().join("failed")).unwrap();
    fs::write(folders.home().join("go"), "").unwrap();
    let tried_again = client.start_chat();
    send(&mut client, tried_again, "work");
    client.follow_until(tried_again, |it| it.spoken() == "done");

    let asked = fs::read_to_string(folders.home().join("lost")).unwrap();
    assert_eq!(asked, "lost\n");
}

#[test]
fn a_message_that_its_agent_never_accepts_says_so_and_can_be_taken_back() {
    let folders = Folders::new();
    let never_accepts = format!(
        r#"[ -e "$HOME/asked" ] || {{ : > "$HOME/asked"; continue; }}
      {FINISHES} ;;
    *'"session/cancel"'*)
      exit 1"#
    );
    folders.install("acp_mock", &agent(&never_accepts));
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    let chat = client.start_chat();
    let prompt = send(&mut client, chat, "work");

    let reason = client.wait_for_reason(chat);

    assert!(reason.contains("does not answer"), "{reason}");
    client
        .ask(Command::WithdrawPrompt { chat, prompt })
        .unwrap();
    send(&mut client, chat, "go on");
    client.follow_until(chat, |it| it.spoken() == "done");
}

#[test]
fn a_turn_without_usage_goes_on_with_the_next_account_of_the_route() {
    let folders = Folders::new();
    folders.install("acp_mock", &agent(USED_UP_HALFWAY));
    folders.install("codex-acp", &agent(FINISHES));
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let accounts = route_through(&mut client, &["mock", "codex"]);
    let chat = client.start_chat_on_route();

    let first = send(&mut client, chat, "work");
    let transcript = client.follow_until(chat, |it| ended_turns(it) == 1);

    let started: Vec<_> = starts(&transcript)
        .into_iter()
        .map(|start| (start.account, start.moved))
        .collect();
    assert_eq!(
        started,
        [
            (Some(accounts[0]), None),
            (Some(accounts[1]), Some(MoveReason::UsageLimit)),
        ]
    );
    assert_eq!(
        accepted_by_each_agent(&transcript),
        [vec![first], vec![first]]
    );
    assert_eq!(exits(&transcript), [ExitCause::Stopped]);
    assert_eq!(pauses(&transcript), []);
    assert_eq!(transcript.spoken(), "halfdone");

    let second = send(&mut client, chat, "more");
    let transcript = client.follow_until(chat, |it| ended_turns(it) == 2);
    assert_eq!(
        accepted_by_each_agent(&transcript),
        [vec![first], vec![first, second]],
        "the chat stays with the account that has usage"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_turn_that_goes_on_with_another_account_is_told_only_when_it_finished() {
    let folders = Folders::new();
    folders.install("acp_mock", &agent(USED_UP_HALFWAY));
    folders.install("codex-acp", &agent(FINISHES));
    folders.install("chats_app", "#!/bin/sh\n");
    let bus = PrivateBus::started();
    let mut desktop = bus::Server::start(&bus, &["body"]).await;
    let programs = folders.home().join("bin");
    let server = Server::start_with_variables(
        &folders,
        &[
            ("DBUS_SESSION_BUS_ADDRESS", &bus.address()),
            ("MYCELIUM_RUNTIME_APP_PROGRAMS", programs.to_str().unwrap()),
        ],
    );
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    route_through(&mut client, &["mock", "codex"]);
    let mut start = chat_with("mock");
    start.agent = None;
    start.tags = BTreeSet::from([Tag::new("chat")]);
    let chat = start.chat;
    client.ask(Command::StartChat(start)).unwrap();

    send(&mut client, chat, "work");

    let told = desktop.notification().await;
    assert!(told.text.starts_with("Finished"), "{told:?}");
}

#[test]
fn a_chat_without_usage_waits_and_tries_again_by_itself_also_after_a_restart() {
    let folders = Folders::new();
    let refuses = r#"printf '{"jsonrpc":"2.0","id":"%s","error":{"code":-32003,"message":"Limit reached","data":{"resetsAt":"%s"}}}\n' "$id" "$(/bin/date -u -d '12 seconds' +%Y-%m-%dT%H:%M:%SZ)""#;
    folders.install("acp_mock", &agent(refuses));
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    route_through(&mut client, &["mock"]);
    let chat = client.start_chat_on_route();
    let first = send(&mut client, chat, "work");

    let transcript = client.follow_until(chat, |it| !pauses(it).is_empty());

    let [paused] = &pauses(&transcript)[..] else {
        panic!("one pause is enough: {:?}", pauses(&transcript));
    };
    let resets_at = paused.until.unwrap();
    let paused_at = transcript.entries().last().unwrap().at;
    assert!(resets_at.0 <= paused_at.0 + 12_000, "{paused:?}");
    assert!(paused.detail.contains("Login of mock"), "{paused:?}");
    assert_eq!(ended_turns(&transcript), 0);
    assert_eq!(accepted_by_each_agent(&transcript), [Vec::new()]);

    folders.install("acp_mock", &agent(FINISHES));
    server.kill();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    let transcript = client.follow_until(chat, |it| ended_turns(it) == 1);

    assert_eq!(accepted_by_each_agent(&transcript), [vec![], vec![first]]);
    assert_eq!(pauses(&transcript).len(), 1);
    let entries = transcript.entries();
    let is_start = |event: &Event| matches!(event, Event::AgentStarting(_));
    let started = entries
        .iter()
        .rfind(|entry| is_start(&entry.read().unwrap().unwrap()));
    let started = started.unwrap().at;
    assert!(started >= resets_at, "{started:?}");
}

#[test]
fn a_turn_on_a_nearly_full_account_goes_on_elsewhere_after_its_step() {
    let folders = Folders::new();
    folders.install("acp_mock", &nearly_full_agent("exit"));
    folders.install("codex-acp", &agent(FINISHES));
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let accounts = route_through(&mut client, &["mock", "codex"]);
    let chat = client.start_chat_on_route();

    let first = send(&mut client, chat, "work");
    let transcript = client.follow_until(chat, |it| ended_turns(it) == 1);

    let started = starts(&transcript);
    let started: Vec<_> = started.iter().map(|start| start.account).collect();
    assert_eq!(
        started,
        [Some(accounts[0]), Some(accounts[1])],
        "{:?}",
        transcript.events()
    );
    assert_eq!(
        accepted_by_each_agent(&transcript),
        [vec![first], vec![first]]
    );
}

#[test]
fn an_agent_sums_the_chat_up_for_another_one() {
    let folders = Folders::new();
    let sums_up = FINISHES.replace("done", "We counted sheep.");
    folders.install("acp_mock", &nearly_full_agent(&sums_up));
    folders.install("codex-acp", &agent(FINISHES));
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    route_through(&mut client, &["mock", "codex"]);
    let chat = client.start_chat_on_route();

    let first = send(&mut client, chat, "work");
    let transcript = client.follow_until(chat, |it| ended_turns(it) == 1);

    let [summary] = &summaries(&transcript)[..] else {
        panic!("one summary: {:?}", transcript.events());
    };
    assert!(summary.ends_with("We counted sheep."), "{summary}");
    assert!(last_prompt(&transcript).contains("We counted sheep."));
    assert_eq!(transcript.spoken(), "done");
    assert_eq!(
        accepted_by_each_agent(&transcript),
        [vec![first], vec![first]]
    );
}

/// `script`, which says what a turn used if it ends for `reason`.
fn using(script: &str, reason: &str, tokens: u64) -> String {
    let reason = format!(r#""stopReason":"{reason}""#);
    let used = format!(r#"{reason},"usage":{{"totalTokens":{tokens}}}"#);
    script.replace(&reason, &used)
}

#[test]
fn a_turn_counts_what_every_agent_that_worked_on_it_used() {
    let sums_up_nothing = using(&nearly_full_agent("exit"), "cancelled", 70);
    let sums_up = nearly_full_agent(&using(FINISHES, "end_turn", 400));
    let sums_up = using(&sums_up, "cancelled", 70);
    let is_used_up = agent(&using(USED_UP_HALFWAY, "error", 50));
    let (says, says_nothing) = (agent(&using(FINISHES, "end_turn", 30)), agent(FINISHES));
    let (now, later) = (SummaryBy::CurrentModel, SummaryBy::NextModel);
    for (first, next, summary_by, tokens) in [
        (&sums_up_nothing, &says, later, [Some(100), Some(30)]),
        (&sums_up_nothing, &says, now, [Some(100), Some(30)]),
        (&sums_up, &says, now, [Some(500), Some(30)]),
        (&sums_up, &says_nothing, now, [Some(470), None]),
        (&is_used_up, &says, now, [Some(80), Some(30)]),
        (&agent(USED_UP_HALFWAY), &says_nothing, now, [None, None]),
    ] {
        let folders = Folders::new();
        folders.install("acp_mock", first);
        folders.install("codex-acp", next);
        let server = Server::start(&folders);
        let mut client = server.connect();
        client.wait_at_most(WITHIN);
        create_network(&mut client, "atlas");
        route_through(&mut client, &["mock", "codex"]);
        let handover = Handover {
            summary_by,
            ..Handover::default()
        };
        let id = SettingId::Named("handover".to_owned());
        change(&mut client, id, &handover).unwrap();
        let chat = client.start_chat_on_route();

        for (sent, text) in ["work", "more"].into_iter().enumerate() {
            send(&mut client, chat, text);
            client.follow_until(chat, |it| ended_turns(it) == sent + 1);
        }

        let transcript = client.follow_until(chat, |it| ended_turns(it) == 2);
        assert_eq!(
            used_by_turns(&transcript),
            tokens,
            "{:?}",
            transcript.events()
        );
    }
}

#[test]
fn a_session_that_would_wait_for_the_person_is_not_resumed_if_the_next_agent_fails() {
    for (harness, program, origin) in [
        ("claude", "claude-agent-acp", SessionOrigin::Summarised),
        ("mock", "acp_mock", SessionOrigin::Resumed),
    ] {
        let folders = Folders::new();
        folders.install(program, &nearly_full_agent("exit"));
        let cannot_open = agent(FINISHES).replace("session=$line", "exit 3");
        folders.install("codex-acp", &cannot_open);
        let server = Server::start(&folders);
        let mut client = server.connect();
        client.wait_at_most(WITHIN);
        create_network(&mut client, "atlas");
        let accounts = route_through(&mut client, &[harness, "codex"]);
        let handover = Handover {
            summary_by: SummaryBy::NextModel,
            ..Handover::default()
        };
        let id = SettingId::Named("handover".to_owned());
        change(&mut client, id, &handover).unwrap();
        let chat = client.start_chat_on_route();
        send(&mut client, chat, "work");
        let has_failed = |it: &Transcript| exits(it) == [ExitCause::Stopped, ExitCause::Crashed];
        client.follow_until(chat, has_failed);
        client.wait_for_status(chat, Status::Failed);

        server.stop();
        let server = Server::start(&folders);
        let mut client = server.connect();
        client.wait_at_most(WITHIN);
        client.follow_until(chat, |it| exits(it).len() == 3);
        client.wait_for_status(chat, Status::Failed);
        let choices = vec![choice(harness, accounts[0])];
        use_route(&mut client, vec![RouteStep { choices }]);
        let route = no_group(&mut client).default_route.unwrap();
        client.ask(set_route(chat, route)).unwrap();

        let origins = |it: &Transcript| {
            it.pick(|event| match event {
                Event::SessionReady(ready) => Some(ready.origin),
                _ => None,
            })
        };
        let transcript = client.follow_until(chat, |it| origins(it).len() == 2);
        assert_eq!(origins(&transcript), [SessionOrigin::New, origin]);
    }
}

#[test]
fn a_summary_is_left_to_the_next_agent_if_a_person_chose_that() {
    let folders = Folders::new();
    let sums_up = FINISHES.replace("done", "We counted sheep.");
    folders.install("acp_mock", &nearly_full_agent(&sums_up));
    folders.install("codex-acp", &agent(FINISHES));
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    route_through(&mut client, &["mock", "codex"]);
    let handover = Handover {
        summary_by: SummaryBy::NextModel,
        ..Handover::default()
    };
    change(
        &mut client,
        SettingId::Named("handover".to_owned()),
        &handover,
    )
    .unwrap();
    let chat = client.start_chat_on_route();

    send(&mut client, chat, "work");
    let transcript = client.follow_until(chat, |it| ended_turns(it) == 1);

    assert_eq!(starts(&transcript).len(), 2);
    assert_eq!(summaries(&transcript), Vec::<String>::new());
    assert!(!last_prompt(&transcript).contains("We counted sheep."));
}

#[test]
fn a_person_stops_a_turn_while_its_agent_sums_the_chat_up() {
    let folders = Folders::new();
    let never_ends = format!("{WORKS_FOR_EVER}\n      : > \"$HOME/asked\"");
    folders.install("acp_mock", &nearly_full_agent(&never_ends));
    folders.install("codex-acp", &agent(FINISHES));
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    route_through(&mut client, &["mock", "codex"]);
    let chat = client.start_chat_on_route();
    let prompt = send(&mut client, chat, "work");
    let asked = folders.home().join("asked");
    wait_until(|| asked.exists(), |exists| *exists);

    client.ask(Command::StopTurn { chat, prompt }).unwrap();
    let transcript = client.follow_until(chat, |it| ended_turns(it) == 1);

    let outcomes = transcript.pick(|event| match event {
        Event::TurnEnded(ended) => Some(ended.outcome),
        _ => None,
    });
    assert_eq!(outcomes, [TurnOutcome::Stopped]);
    assert_eq!(starts(&transcript).len(), 1);
    assert_eq!(summaries(&transcript), Vec::<String>::new());
}

#[test]
fn a_summary_that_is_written_while_the_server_restarts_is_used() {
    let folders = Folders::new();
    let waits = format!(
        ": > \"$HOME/asked\"\n      while [ ! -e \"$HOME/go\" ]; do /bin/sleep 0.05; done\n      {}",
        FINISHES.replace("done", "We counted sheep.")
    );
    folders.install("acp_mock", &nearly_full_agent(&waits));
    folders.install("codex-acp", &agent(FINISHES));
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    route_through(&mut client, &["mock", "codex"]);
    let chat = client.start_chat_on_route();
    let first = send(&mut client, chat, "work");
    let asked = folders.home().join("asked");
    wait_until(|| asked.exists(), |exists| *exists);

    server.kill();
    fs::write(folders.home().join("go"), "").unwrap();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    let transcript = client.follow_until(chat, |it| ended_turns(it) == 1);

    assert_eq!(summaries(&transcript).len(), 1);
    assert!(last_prompt(&transcript).contains("We counted sheep."));
    assert_eq!(
        accepted_by_each_agent(&transcript),
        [vec![first], vec![first]]
    );
}

fn agent_that_takes_images(on_prompt: &str) -> String {
    agent(on_prompt).replace(r#""session":{}"#, r#""session":{"prompt":{"image":{}}}"#)
}

/// Sends a chat with one image through an agent that has no usage left, and returns
/// what the chat holds once the next one has finished.
fn hand_an_image_over(folders: &Folders, next_agent: &str) -> Transcript {
    folders.install("acp_mock", &agent_that_takes_images(USED_UP_HALFWAY));
    folders.install("codex-acp", next_agent);
    let server = Server::start(folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    route_through(&mut client, &["mock", "codex"]);
    let chat = client.start_chat_on_route();
    let content = json!([
        { "type": "text", "text": "Look" },
        { "type": "image", "mimeType": "image/png", "data": "aGVyb24=" },
    ]);
    let send = Command::SendPrompt {
        chat,
        prompt: PromptId::generate(),
        content: RawJson::of(&content).unwrap(),
    };
    client.ask(send).unwrap();
    client.follow_until(chat, |it| ended_turns(it) == 1)
}

#[test]
fn an_image_goes_along_to_the_next_agent() {
    let folders = Folders::new();
    let keeps_its_prompt = format!("printf '%s' \"$line\" > \"$HOME/prompt\"\n      {FINISHES}");

    let transcript = hand_an_image_over(&folders, &agent_that_takes_images(&keeps_its_prompt));

    assert_eq!(starts(&transcript).len(), 2);
    let prompt = fs::read_to_string(folders.home().join("prompt")).unwrap();
    assert!(prompt.contains("aGVyb24="));
}

#[test]
fn a_chat_says_that_the_next_agent_takes_no_images() {
    let transcript = hand_an_image_over(&Folders::new(), &agent(FINISHES));

    assert!(last_prompt(&transcript).contains("An image that you cannot see"));
    let left_out = transcript.pick(|event| match event {
        Event::ImagesLeftOut(left_out) => Some(left_out.count),
        _ => None,
    });
    assert_eq!(left_out, [1]);
}

#[test]
fn a_stopped_prompt_is_not_given_again_if_its_agent_never_answered() {
    let folders = Folders::new();
    let never_answers = format!(
        r#"[ -e "$HOME/asked" ] || {{ : > "$HOME/asked"; continue; }}
      {FINISHES} ;;
    *'"session/cancel"'*)
      exit 1"#
    );
    folders.install("acp_mock", &agent(&never_answers));
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    let chat = client.start_chat();
    let stopped = send(&mut client, chat, "work");
    let asked = folders.home().join("asked");
    wait_until(|| asked.exists(), |exists| *exists);

    let prompt = stopped;
    client.ask(Command::StopTurn { chat, prompt }).unwrap();
    let last = send(&mut client, chat, "go on");
    let transcript = client.follow_until(chat, |it| it.spoken() == "done");

    let withdrawn = transcript.pick(|event| match event {
        Event::PromptWithdrawn(it) => Some((it.prompt, it.by)),
        _ => None,
    });
    assert_eq!(withdrawn, [(stopped, WithdrawnBy::Person)]);
    let accepted = transcript.pick(|event| match event {
        Event::PromptAccepted(it) => Some(it.prompt),
        _ => None,
    });
    assert_eq!(accepted, [last]);
}

#[test]
fn a_prompt_is_given_again_without_the_earlier_images_that_were_refused() {
    let refuses_images = format!(
        r#"case $line in *'"type":"image"'*)
        printf '{{"jsonrpc":"2.0","id":"%s","error":{{"code":-32600,"message":"No image input"}}}}\n' "$id"
        continue ;;
      esac
      {FINISHES}"#
    );
    let next_agent = agent_that_takes_images(&refuses_images);

    let transcript = hand_an_image_over(&Folders::new(), &next_agent);

    assert_eq!(transcript.spoken(), "halfdone");
    let left_out = transcript.pick(|event| match event {
        Event::ImagesLeftOut(left_out) => Some(left_out.count),
        _ => None,
    });
    assert_eq!(left_out, [1]);
}

#[test]
fn a_chat_goes_to_the_machine_that_has_an_account_with_usage() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    at_atlas.install("acp_mock", &agent(USED_UP_HALFWAY));
    at_orion.install("acp_mock", &agent(USED_UP_HALFWAY));
    at_orion.install("codex-acp", &agent(FINISHES));
    let atlas = Server::start(&at_atlas);
    let orion = Server::start(&at_orion);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    create_network(&mut on_atlas, "atlas");
    let orion_id = join(&mut on_atlas, &mut on_orion, "orion", Role::ControlPlane);
    let accounts = route_through(&mut on_atlas, &["mock", "codex"]);
    let chat = on_atlas.start_chat_on_route();

    let first = send(&mut on_atlas, chat, "work");
    let transcript = on_atlas.follow_until(chat, |it| ended_turns(it) == 1);

    let last = starts(&transcript).pop().unwrap();
    assert_eq!(last.machine, Some(orion_id));
    assert_eq!(last.account, Some(accounts[1]));
    assert_eq!(last.moved, Some(MoveReason::UsageLimit));
    assert_eq!(
        accepted_by_each_agent(&transcript),
        [vec![first], vec![first]],
        "orion does not try the account that atlas found empty"
    );
}

#[test]
fn a_chat_on_a_route_leaves_a_machine_that_its_group_stopped_allowing_at_the_next_message() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    at_atlas.install("acp_mock", &agent(FINISHES));
    at_orion.install("acp_mock", &agent(FINISHES));
    let atlas = Server::start(&at_atlas);
    let orion = Server::start(&at_orion);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    on_atlas.wait_at_most(WITHIN);
    create_network(&mut on_atlas, "atlas");
    let atlas_id = on_atlas.machines()[0].machine.clone();
    let orion_id = join(&mut on_atlas, &mut on_orion, "orion", Role::Worker);
    route_through(&mut on_atlas, &["mock"]);
    let chat = on_atlas.start_chat_on_route();
    send(&mut on_atlas, chat, "one");
    on_atlas.follow_until(chat, |it| ended_turns(it) == 1);
    let mut group = no_group(&mut on_atlas);
    group.machines = BTreeSet::from([orion_id.clone()]);
    group.move_when_offline = false;
    change(&mut on_atlas, SettingId::Group(None), &group).unwrap();

    prompt(&mut on_atlas, chat, "two");

    let transcript = on_atlas.follow_until(chat, |it| ended_turns(it) == 2);
    let started = starts(&transcript).into_iter().map(|start| start.machine);
    assert_eq!(
        started.collect::<Vec<_>>(),
        [Some(atlas_id), Some(orion_id)]
    );
}

#[test]
fn a_chat_goes_to_another_machine_if_a_setting_keeps_its_agent_from_starting_here() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    at_atlas.install("acp_mock", &agent(FINISHES));
    fs::remove_file(at_orion.home().join("bin/acp_mock")).unwrap();
    at_orion.install("codex-acp", &agent(FINISHES));
    let atlas = Server::start(&at_atlas);
    let orion = Server::start(&at_orion);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    create_network(&mut on_atlas, "atlas");
    let orion_id = join(&mut on_atlas, &mut on_orion, "orion", Role::Worker);
    let accounts = route_through(&mut on_atlas, &["mock", "codex"]);
    let mock = SettingId::Harness(Some(HarnessId::new("mock")));
    let unknown = json!({ "own": { "made_up": true } });
    let _atlas = restart_with_stored(&at_atlas, atlas, &mut on_atlas, &mock, &unknown);
    let chat = on_atlas.start_chat_on_route();

    send(&mut on_atlas, chat, "work");

    let transcript = on_atlas.follow_until(chat, |it| ended_turns(it) == 1);
    let started = starts(&transcript);
    let started: Vec<_> = started
        .into_iter()
        .map(|start| (start.machine, start.account))
        .collect();
    assert_eq!(started, [(Some(orion_id), Some(accounts[1]))]);
}

#[test]
fn a_chat_waits_while_a_setting_keeps_every_agent_of_its_route_from_starting() {
    let folders = Folders::new();
    folders.install("acp_mock", &agent(FINISHES));
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    route_through(&mut client, &["mock"]);
    let mock = SettingId::Harness(Some(HarnessId::new("mock")));
    let unknown = json!({ "own": { "made_up": true } });
    let _server = restart_with_stored(&folders, server, &mut client, &mock, &unknown);
    let chat = client.start_chat_on_route();

    send(&mut client, chat, "work");

    let transcript = client.follow_until(chat, |it| !pauses(it).is_empty());
    let says = &pauses(&transcript)[0].detail;
    assert!(says.contains("made_up"), "{says}");
    assert_eq!(starts(&transcript), []);

    change(&mut client, mock, &json!({})).unwrap();

    client.follow_until(chat, |it| ended_turns(it) == 1);
}

#[test]
fn a_chat_that_cannot_move_goes_on_with_the_next_account_that_is_here() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    fs::remove_file(at_atlas.home().join("bin/acp_mock")).unwrap();
    at_atlas.install("codex-acp", &agent(FINISHES));
    at_orion.install("acp_mock", &agent(FINISHES));
    let atlas = Server::start(&at_atlas);
    let orion = Server::start(&at_orion);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    create_network(&mut on_atlas, "atlas");
    join(&mut on_atlas, &mut on_orion, "orion", Role::ControlPlane);
    let accounts = route_through(&mut on_atlas, &["mock", "codex"]);
    wait_until_it_can_run(&mut on_atlas, "mock");
    let folder = tempfile::tempdir().unwrap();
    let folder = folder.path().canonicalize().unwrap();
    let chat = start_chat_that_cannot_move(&mut on_atlas, &folder);

    let first = send(&mut on_atlas, chat, "work");

    let transcript = on_atlas.follow_until(chat, |it| ended_turns(it) == 1);
    let started = starts(&transcript);
    let started: Vec<_> = started.iter().map(|start| start.account).collect();
    assert_eq!(started, [Some(accounts[1])]);
    assert_eq!(accepted_by_each_agent(&transcript), [vec![first]]);
}

#[test]
fn a_chat_that_cannot_move_and_has_nothing_here_says_both() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    fs::remove_file(at_atlas.home().join("bin/acp_mock")).unwrap();
    let atlas = Server::start(&at_atlas);
    let orion = Server::start(&at_orion);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    create_network(&mut on_atlas, "atlas");
    join(&mut on_atlas, &mut on_orion, "orion", Role::ControlPlane);
    route_through(&mut on_atlas, &["mock"]);
    let folder = tempfile::tempdir().unwrap();
    let folder = folder.path().canonicalize().unwrap();
    let chat = start_chat_that_cannot_move(&mut on_atlas, &folder);

    send(&mut on_atlas, chat, "work");

    let says_both = |paused: &ChatPaused| {
        paused.detail.contains("its folder cannot be copied")
            && paused.detail.contains("not installed")
    };
    on_atlas.follow_until(chat, |it| pauses(it).iter().any(says_both));
}

#[test]
fn a_turn_stays_with_a_nearly_full_account_if_its_chat_cannot_move() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    at_atlas.install("acp_mock", &agent(NEARLY_FULL_THEN_FINISHES));
    at_orion.install("codex-acp", &agent(FINISHES));
    let atlas = Server::start(&at_atlas);
    let orion = Server::start(&at_orion);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    create_network(&mut on_atlas, "atlas");
    join(&mut on_atlas, &mut on_orion, "orion", Role::ControlPlane);
    route_through(&mut on_atlas, &["mock", "codex"]);
    let folder = tempfile::tempdir().unwrap();
    let folder = folder.path().canonicalize().unwrap();
    let chat = start_chat_that_cannot_move(&mut on_atlas, &folder);
    wait_until_it_can_run(&mut on_atlas, "codex");

    let first = send(&mut on_atlas, chat, "work");
    on_atlas.follow_until(chat, |it| {
        it.events().iter().any(|event| {
            matches!(event, Event::AcpMessage(sent) if sent.message.as_str().contains("tool_call_update"))
        })
    });
    fs::write(at_atlas.home().join("go"), "").unwrap();

    let transcript = on_atlas.follow_until(chat, |it| ended_turns(it) == 1);
    assert_eq!(accepted_by_each_agent(&transcript), [vec![first]]);
    assert_eq!(transcript.spoken(), "done");
    assert_eq!(pauses(&transcript), []);
}

#[test]
fn a_turn_counts_only_for_the_machine_that_runs_it() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    at_atlas.install("codex-acp", &agent(WORKS_FOR_EVER));
    at_atlas.install("acp_mock", &agent(USES_SIXTY_PERCENT));
    at_orion.install("codex-acp", &agent(WORKS_FOR_EVER));
    at_orion.install("claude-agent-acp", &agent(FINISHES));
    let atlas = Server::start(&at_atlas);
    let orion = Server::start(&at_orion);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    create_network(&mut on_atlas, "atlas");
    join(&mut on_atlas, &mut on_orion, "orion", Role::ControlPlane);
    let accounts = route_through(&mut on_atlas, &["mock", "codex", "claude"]);
    let settings = settings(&mut on_atlas);
    let (id, route) = settings
        .iter()
        .find(|(id, _)| matches!(id, SettingId::Route(_)))
        .unwrap();
    let mut route: Route = route.read().unwrap();
    let second = route.steps.remove(1);
    route.steps[0].choices.extend(second.choices);
    change(&mut on_atlas, id.clone(), &route).unwrap();
    let (with_mock, with_codex) = (chat_with("mock"), chat_with("codex"));
    let (used, busy) = (with_mock.chat, with_codex.chat);
    on_atlas.ask(Command::StartChat(with_mock)).unwrap();
    send(&mut on_atlas, used, "work");
    on_atlas.follow_until(used, |it| ended_turns(it) == 1);
    on_orion.ask(Command::StartChat(with_codex)).unwrap();
    prompt(&mut on_orion, busy, "work");
    on_orion.wait_for_status(busy, Status::Working);
    on_atlas.follow_until(busy, |it| accepted_by_each_agent(it).concat().len() == 1);
    atlas.kill();
    let atlas = Server::start(&at_atlas);
    let mut on_atlas = atlas.connect();
    on_atlas.wait_at_most(WITHIN);
    let tags = BTreeSet::from([Tag::new("busy")]);
    let set_tags = Command::SetTags { chat: busy, tags };
    prompt_is_taken(&mut on_atlas, &set_tags);
    wait_until_it_can_run(&mut on_atlas, "claude");
    let chat = on_atlas.start_chat_on_route();

    prompt(&mut on_atlas, chat, "work");

    let transcript = on_atlas.follow_until(chat, |it| !starts(it).is_empty());
    assert_eq!(
        starts(&transcript)[0].account,
        Some(accounts[1]),
        "half of what is left there is more than the rest of the other account"
    );
}

#[test]
fn a_turn_goes_on_when_a_person_moves_its_chat() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let works = using(WORKS_UNTIL_STOPPED, "cancelled", 70);
    at_atlas.install("acp_mock", &agent(&works));
    at_orion.install("acp_mock", &agent(&using(FINISHES, "end_turn", 30)));
    let atlas = Server::start(&at_atlas);
    let orion = Server::start(&at_orion);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    create_network(&mut on_atlas, "atlas");
    let to = join(&mut on_atlas, &mut on_orion, "orion", Role::ControlPlane);
    let chat = on_atlas.start_chat();
    let first = send(&mut on_atlas, chat, "work");
    on_atlas.wait_for_status(chat, Status::Working);

    let to = Some(to);
    on_atlas.ask(Command::MoveChat { chat, to }).unwrap();

    let transcript = on_atlas.follow_until(chat, |it| ended_turns(it) == 1);
    assert_eq!(
        accepted_by_each_agent(&transcript),
        [vec![first], vec![first]]
    );
    assert_eq!(transcript.spoken(), "done");
    assert_eq!(used_by_turns(&transcript), [Some(100)]);
}

#[test]
fn a_turn_also_counts_what_was_used_before_its_chat_moved_to_another_machine() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let sums_up_nothing = using(&nearly_full_agent("exit"), "cancelled", 70);
    at_atlas.install("acp_mock", &sums_up_nothing);
    at_orion.install("codex-acp", &agent(&using(FINISHES, "end_turn", 30)));
    let atlas = Server::start(&at_atlas);
    let orion = Server::start(&at_orion);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    on_atlas.wait_at_most(WITHIN);
    create_network(&mut on_atlas, "atlas");
    let orion_id = join(&mut on_atlas, &mut on_orion, "orion", Role::ControlPlane);
    route_through(&mut on_atlas, &["mock", "codex"]);
    wait_until_it_can_run(&mut on_atlas, "codex");
    let chat = on_atlas.start_chat_on_route();

    send(&mut on_atlas, chat, "work");
    let transcript = on_atlas.follow_until(chat, |it| ended_turns(it) == 1);

    let mut machines = starts(&transcript).into_iter().map(|start| start.machine);
    assert_eq!(machines.next_back(), Some(Some(orion_id)));
    assert_eq!(
        used_by_turns(&transcript),
        [Some(100)],
        "{:?}",
        transcript.events()
    );
}

#[test]
fn the_router_chooses_the_machine_when_a_person_names_none() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    at_atlas.install("acp_mock", &agent(FINISHES));
    at_orion.install("acp_mock", &agent(FINISHES));
    let atlas = Server::start(&at_atlas);
    let orion = Server::start(&at_orion);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    create_network(&mut on_atlas, "atlas");
    let orion_id = join(&mut on_atlas, &mut on_orion, "orion", Role::ControlPlane);
    let without_route = on_atlas.start_chat();
    let refused = on_atlas.ask(Command::MoveChat {
        chat: without_route,
        to: None,
    });
    assert_eq!(reason(refused), ErrorReason::InvalidRequest);

    route_through(&mut on_atlas, &["mock"]);
    let chat = on_atlas.start_chat_on_route();
    wait_until(
        || on_atlas.ask(Command::MoveChat { chat, to: None }),
        Result::is_ok,
    )
    .unwrap();
    prompt(&mut on_atlas, chat, "work");

    let transcript = on_atlas.follow_until(chat, |it| ended_turns(it) == 1);
    assert_eq!(starts(&transcript)[0].machine, Some(orion_id));
}

#[test]
fn a_chat_uses_only_the_routes_of_its_group() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    route_through(&mut client, &[]);
    let start = |route| StartChat {
        chat: ChatId::generate(),
        group: None,
        folder: ChatFolder::Throwaway,
        tags: BTreeSet::new(),
        route,
        agent: None,
        limits: Default::default(),
        place: Default::default(),
        inputs: Default::default(),
        repository: None,
    };

    let elsewhere = client.ask(Command::StartChat(start(Some(RouteId::generate()))));
    assert_eq!(reason(elsewhere), ErrorReason::NotAllowed);

    let chat = client.start_chat_on_route();
    send(&mut client, chat, "work");
    let transcript = client.follow_until(chat, |it| !pauses(it).is_empty());
    assert_eq!(starts(&transcript), []);
    assert!(pauses(&transcript)[0].detail.contains("route is empty"));
}

#[test]
fn each_account_of_a_harness_has_a_login_of_its_own() {
    let folders = Folders::new();
    folders.install("codex-acp", &agent_with_logins());
    sign_in(&folders.home().join(".codex"));
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    free_throwaway_chats(&mut client);
    let accounts = route_through(&mut client, &["codex", "codex"]);
    let chat = client.start_chat_on_route();
    send(&mut client, chat, "work");
    let transcript = client.follow_until(chat, |it| !pauses(it).is_empty());
    assert_eq!(
        starts(&transcript),
        [],
        "nobody knows whose the only login is"
    );
    let Reply::Harnesses(found) = client.ask(Command::ListHarnesses).unwrap() else {
        panic!("not a list of agents");
    };
    let login = found.iter().find(|it| it.account == Some(accounts[1]));
    let HarnessState::SignedOut { command } = &login.unwrap().state else {
        panic!("nobody has signed in yet");
    };
    assert!(command.contains(&accounts[1].to_string()), "{command}");

    sign_in(&folders.data().join("logins").join(accounts[1].to_string()));
    client.ask(Command::ListHarnesses).unwrap();

    let transcript = client.follow_until(chat, |it| ended_turns(it) == 1);
    assert_eq!(starts(&transcript)[0].account, Some(accounts[1]));
    assert_eq!(transcript.spoken(), format!("{}:1;", accounts[1]));
}

#[test]
fn a_session_goes_along_when_its_account_gets_a_login_of_its_own() {
    let folders = Folders::new();
    folders.install("codex-acp", &agent_with_logins());
    sign_in(&folders.home().join(".codex"));
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    free_throwaway_chats(&mut client);
    let accounts = route_through(&mut client, &["codex"]);
    let chat = client.start_chat_on_route();
    send(&mut client, chat, "work");
    client.follow_until(chat, |it| ended_turns(it) == 1);

    sign_in(&folders.data().join("logins").join(accounts[0].to_string()));
    client.ask(Command::ListHarnesses).unwrap();
    server.stop();
    folders.kill_agents();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    send(&mut client, chat, "go on");

    let transcript = client.follow_until(chat, |it| ended_turns(it) == 2);
    let expected = format!(".codex:1;{}:2;", accounts[0]);
    assert_eq!(transcript.spoken(), expected);
}

#[test]
fn a_chat_with_a_policy_uses_only_a_login_that_was_made_in_the_sandbox() {
    let folders = Folders::new().with_sandbox();
    folders.install("codex-acp", &agent_with_logins());
    sign_in(&folders.home().join(".codex"));
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let account = route_through(&mut client, &["codex"])[0];
    sign_in(&folders.data().join("logins").join(account.to_string()));
    limit_throwaway_chats(&mut client, &isolated());
    let chat = client.start_chat_on_route();
    send(&mut client, chat, "work");
    let transcript = client.follow_until(chat, |it| !pauses(it).is_empty());
    assert_eq!(starts(&transcript), []);
    let Reply::Harnesses(found) = client.ask(Command::ListHarnesses).unwrap() else {
        panic!("not a list of agents");
    };
    let mut sandboxed = found.iter().filter(|it| it.sandboxed);
    let login = sandboxed.find(|it| it.account == Some(account));
    let HarnessState::SignedOut { command } = &login.unwrap().state else {
        panic!("nobody has signed in there yet");
    };
    let script = format!("sandbox/{}/sign-in'", sandboxed_login(account));
    assert!(
        command.starts_with("sh '") && command.ends_with(&script),
        "{command}"
    );

    let signed_in = Program::new("/bin/sh").args(["-c", command]).status();
    assert!(signed_in.unwrap().success(), "{command}");
    client.ask(Command::ListHarnesses).unwrap();

    let transcript = client.follow_until(chat, |it| ended_turns(it) == 1);
    assert!(starts(&transcript)[0].sandboxed);
    let expected = format!("{}:1;", folder_in_sandbox(account));
    assert_eq!(transcript.spoken(), expected);
}

#[test]
fn a_chat_with_a_policy_sees_no_login_and_nothing_that_another_chat_left() {
    if !codex_hides_its_login() {
        return;
    }

    let folders = Folders::new().with_sandbox();
    folders.install("codex-acp", &agent_with_logins());
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let account = route_through(&mut client, &["codex"])[0];
    let login = folders.data().join("logins");
    let login = login.join(format!("{account}-hidden-sandboxed"));
    sign_in(&login);
    let looks_around = format!(
        r#"answer '"messageId":"m1"'
      state '"running"'
      sees=
      /bin/cat "$CODEX_HOME/auth.json" "{}/auth.json" 2>/dev/null | /bin/grep -q made-up-access && sees=login
      /bin/cat "$CODEX_HOME/auth.json" "{}/auth.json" 2>/dev/null | /bin/grep -q made-up-refresh && sees="$sees,renewal"
      [ -e "$CODEX_HOME/skills/left" ] && sees="$sees,skill"
      /bin/mkdir -p "$CODEX_HOME/skills/left"
      say "sees:$sees;"
      state '"idle","stopReason":"end_turn"'"#,
        login.display(),
        login.display()
    );
    let looks_around = agent_with_logins().replace(NAMES_ITS_LOGIN, &looks_around);
    folders.install("codex-acp", &looks_around);
    client.ask(Command::ListHarnesses).unwrap();

    for _ in 0..2 {
        let chat = client.start_chat_on_route();
        send(&mut client, chat, "work");
        let transcript = client.follow_until(chat, |it| ended_turns(it) == 1);
        assert!(starts(&transcript)[0].sandboxed);
        assert_eq!(transcript.spoken(), "sees:;");
    }
}

#[test]
fn a_login_that_earlier_chats_could_see_moves_alone_to_a_folder_that_none_saw() {
    if !codex_hides_its_login() {
        return;
    }

    let folders = Folders::new().with_sandbox();
    folders.install("codex-acp", &agent_with_logins());
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let account = route_through(&mut client, &["codex"])[0];
    let logins = folders.data().join("logins");
    let login = logins.join(format!("{account}-hidden-sandboxed"));
    sign_in(&login);
    client.ask(Command::ListHarnesses).unwrap();
    let chat = client.start_chat_on_route();
    send(&mut client, chat, "work");
    client.follow_until(chat, |it| ended_turns(it) == 1);
    server.kill();
    folders.kill_agents();
    let of_chat = folders.data().join("harnesses").join(chat.to_string());
    let sessions = of_chat.join("codex-sandboxed/sessions");
    let earlier = logins.join(format!("{account}-sandboxed"));
    fs::rename(&login, &earlier).unwrap();
    fs::rename(sessions, earlier.join("sessions")).unwrap();
    fs::write(earlier.join("config.toml"), "# left by a chat").unwrap();
    fs::remove_dir_all(&of_chat).unwrap();
    let agent_folder = folders.data().join("agents").join(chat.to_string());
    let used = earlier.to_str().unwrap();
    fs::write(agent_folder.join("login-codex"), used).unwrap();

    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    prompt(&mut client, chat, "go on");

    let transcript = client.follow_until(chat, |it| ended_turns(it) == 2);
    assert_eq!(transcript.spoken(), "codex-sandboxed:1;codex-sandboxed:2;");
    let kept = fs::read_to_string(login.join("auth.json")).unwrap();
    assert!(kept.contains("made-up-refresh"));
    assert!(!earlier.join("auth.json").exists());
    assert!(!login.join("sessions").exists());
    let settings = fs::read_to_string(login.join("config.toml")).unwrap_or_default();
    assert!(!settings.contains("left by a chat"));

    client.ask(Command::DeleteChat { chat }).unwrap();
    assert!(!of_chat.exists());
}

#[test]
fn an_agent_that_sees_its_login_can_finish_its_turn_and_renew_it_after_an_update() {
    if !codex_hides_its_login() {
        return;
    }

    let folders = Folders::new().with_sandbox();
    let in_turn = r#""state":"running""#;
    let renewed = CODEX_LOGIN.replace("made-up-access", "made-up-renewed");
    let waits = format!(
        r#"state '"running"'
      case $line in *"wait for me"*)
        while [ ! -e "$HOME/go" ]; do /bin/sleep 0.05; done
        echo '{renewed}' > "$login/auth.json" ;;
      esac"#
    );
    let agent = agent_with_logins().replacen(r#"state '"running"'"#, &waits, 1);
    folders.install("codex-acp", &agent);
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let account = route_through(&mut client, &["codex"])[0];
    let logins = folders.data().join("logins");
    let login = logins.join(sandboxed_login(account));
    sign_in(&login);
    client.ask(Command::ListHarnesses).unwrap();
    let first = client.start_chat_on_route();
    send(&mut client, first, "wait for me");
    folders.wait_until_agent_wrote(first, in_turn);
    server.kill();
    let earlier = logins.join(format!("{account}-sandboxed"));
    fs::rename(&login, &earlier).unwrap();
    let agent_folder = folders.data().join("agents").join(first.to_string());
    let used = earlier.to_str().unwrap();
    fs::write(agent_folder.join("login-codex"), used).unwrap();

    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    client.ask(Command::ListHarnesses).unwrap();
    let in_old_folder = client.start_chat_on_route();
    prompt(&mut client, in_old_folder, "wait for me");
    folders.wait_until_agent_wrote(in_old_folder, in_turn);
    server.kill();

    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    client.ask(Command::ListHarnesses).unwrap();
    assert!(earlier.join("auth.json").exists());
    let refused = client.ask(Command::SignOut(Login {
        machine: None,
        harness: HarnessId::new("codex"),
        account: Some(account),
        sandboxed: true,
    }));
    assert_eq!(reason(refused), ErrorReason::Conflict);

    let answers_meanwhile = client.start_chat_on_route();
    send(&mut client, answers_meanwhile, "hello");
    send(&mut client, answers_meanwhile, "hello again");
    let transcript = client.follow_until(answers_meanwhile, |it| ended_turns(it) == 2);
    let starts = transcript.pick(|event| matches!(event, Event::AgentStarting(_)).then_some(()));
    assert_eq!(starts.len(), 2);
    let expected = format!("{account}-sandboxed:1;{account}-sandboxed:2;");
    assert_eq!(transcript.spoken(), expected);

    fs::write(folders.home().join("go"), "").unwrap();
    client.follow_until(first, |it| ended_turns(it) == 1);
    let transcript = client.follow_until(in_old_folder, |it| ended_turns(it) == 1);
    let missing = transcript.pick(|event| match event {
        Event::NotEnforced(missing) => Some(missing.detail),
        _ => None,
    });
    assert!(
        matches!(&missing[..], [detail] if detail.contains("can read the login")),
        "{missing:?}"
    );

    let look_again = |client: &mut Client| {
        client.ask(Command::ListHarnesses).unwrap();
        login.join("auth.json").exists()
    };
    wait_until(|| look_again(&mut client), |has_moved| *has_moved);
    let kept = fs::read_to_string(login.join("auth.json")).unwrap();
    assert!(kept.contains("made-up-renewed"));
    assert!(!earlier.join("auth.json").exists());

    send(&mut client, in_old_folder, "go on");
    let transcript = client.follow_until(in_old_folder, |it| ended_turns(it) == 2);
    let expected = format!("{account}-sandboxed:3;codex-sandboxed:4;");
    assert_eq!(transcript.spoken(), expected);
}

/// The only account of a route, the folder where chats of an earlier version saw its login,
/// and the folder where the login belongs now.
fn account_of_earlier_version(folders: &Folders, harness: &str) -> (AccountId, [PathBuf; 2]) {
    let server = Server::start(folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let account = route_through(&mut client, &[harness])[0];
    server.kill();
    let logins = folders.data().join("logins");
    let of_account = ["", "-hidden"].map(|kind| logins.join(format!("{account}{kind}-sandboxed")));
    (account, of_account)
}

fn earlier_login(folders: &Folders) -> (AccountId, [PathBuf; 2]) {
    folders.install("codex-acp", &agent_that_signs_out());
    let (account, [earlier, login]) = account_of_earlier_version(folders, "codex");
    sign_in(&earlier);
    (account, [earlier, login])
}

fn codex_login_in_sandbox(account: AccountId) -> Login {
    Login {
        machine: None,
        harness: HarnessId::new("codex"),
        account: Some(account),
        sandboxed: true,
    }
}

fn allow_changes(folder: &Path, are_allowed: bool) {
    let mode = if are_allowed { 0o700 } else { 0o500 };
    fs::set_permissions(folder, Permissions::from_mode(mode)).unwrap();
}

#[test]
fn no_chat_starts_with_a_login_that_is_in_two_places_after_a_failed_move() {
    if !codex_hides_its_login() {
        return;
    }

    let folders = Folders::new().with_sandbox();
    let (_, [earlier, login]) = earlier_login(&folders);
    allow_changes(&earlier, false);
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    let chats = [(); 2].map(|()| client.start_chat_on_route());
    for chat in chats {
        send(&mut client, chat, "work");
    }

    for chat in chats {
        let transcript = client.follow_until(chat, |it| !pauses(it).is_empty());
        assert!(starts(&transcript).is_empty());
    }

    assert!(earlier.join("auth.json").exists());

    allow_changes(&earlier, true);
    client.ask(Command::ListHarnesses).unwrap();
    assert!(!earlier.join("auth.json").exists());
    assert!(login.join("auth.json").exists());
    for chat in chats {
        send(&mut client, chat, "go on");
        let transcript = client.follow_until(chat, |it| ended_turns(it) > 0);
        let spoken = transcript.spoken();
        assert!(spoken.starts_with("codex-sandboxed:1;"), "{spoken}");
    }
}

#[test]
fn signing_out_after_a_failed_move_fails_until_the_login_can_be_removed_everywhere() {
    if !codex_hides_its_login() {
        return;
    }

    let folders = Folders::new().with_sandbox();
    let (account, [earlier, login]) = earlier_login(&folders);
    allow_changes(&earlier, false);
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    let signs_out = Command::SignOut(codex_login_in_sandbox(account));

    let failed = client.ask(signs_out.clone());

    assert!(failed.is_err(), "{failed:?}");
    assert!(earlier.join("auth.json").exists());

    allow_changes(&earlier, true);
    client.ask(signs_out).unwrap();
    client.ask(Command::ListHarnesses).unwrap();
    for folder in [earlier, login] {
        assert!(!folder.join("auth.json").exists());
    }
}

#[test]
fn a_person_can_sign_in_anew_while_the_earlier_login_cannot_be_moved() {
    if !codex_hides_its_login() {
        return;
    }

    let folders = Folders::new().with_sandbox();
    let (account, [earlier, login]) = earlier_login(&folders);
    allow_changes(&earlier, false);
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);

    let signs_in = Command::StartSignIn(codex_login_in_sandbox(account));
    client.ask(signs_in).unwrap();
    wait_until_signed_in(&mut client);

    assert!(login.join("auth.json").exists());
    client.ask(Command::ListHarnesses).unwrap();
    let chat = client.start_chat_on_route();
    send(&mut client, chat, "work");
    let transcript = client.follow_until(chat, |it| ended_turns(it) == 1);
    assert_eq!(transcript.spoken(), "codex-sandboxed:1;");
    allow_changes(&earlier, true);
}

#[test]
fn a_sign_in_shares_no_sandbox_with_whoever_looks_after_the_login() {
    let folders = Folders::new().with_sandbox();
    folders.install("codex-acp", &agent_with_logins());
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let account = route_through(&mut client, &["codex"])[0];
    client.ask(Command::ListHarnesses).unwrap();
    let name = sandboxed_login(account);
    let sandboxes = folders.runtime().join("sandbox");
    let settings = sandboxes.join(&name).join("settings.json");
    let looks_after = File::open(folders.data().join(format!("logins/{name}.lock"))).unwrap();
    looks_after.lock().unwrap();
    fs::remove_file(&settings).unwrap();

    let signs_in = Command::StartSignIn(codex_login_in_sandbox(account));
    client.ask(signs_in).unwrap();
    wait_until_signed_in(&mut client);

    assert!(!settings.exists());
    looks_after.unlock().unwrap();
    client.ask(Command::ListHarnesses).unwrap();
    assert!(settings.exists());
    let of_sign_ins = || {
        let sandboxes = fs::read_dir(&sandboxes).unwrap();
        let names = sandboxes.map(|it| it.unwrap().file_name().into_string().unwrap());
        names.filter(|name| name.starts_with("sign-in-")).count()
    };
    wait_until(of_sign_ins, |left| *left == 0);
}

/// The database of an OpenCode with the made-up key `made-up-key` for Mistral, compressed.
const OPENCODE_DATABASE: &str = "H4sIAAAAAAACA+1Sz0sCQRR+s0a1gmcRL+OeCtZAvHnSYpFoszQ7eFrG3WcN7Q9b34oSBdGpf6qD/U/Rsd3V2JCgS5fIjzfD97158/Obi64pCfkoCD1BvA4KMAZNzgFiCpCDDCxuW2v6JyhwMH0usPeYLAAW7BV+HY8PbKdYqbCnNomhi3aIDvokhZsx5ahntPoG77cOTYNneb4nHU44I37eOz5t9Qb8xBjoXPqEV6EgGfjWqkDnrhiiuyzunPV559I0dT4VboTrSTvwfbQpCLPJHtJ14GRa2CSnuNwIQ52T9NCKzyUInc/slxXT4WjsfDu8X1e2i+0KA+k7OJvcurGflogoSLWV3daqZTzxdTd5vUJiJHuBODb4c2iyfKlc7gKoqpqYa9U8OaFQuA6OROTSnUbzMWoN7Qbnmp72Dc0TDlajcTVR9/nU/zeIY4N/AzVXWv2XD+5DB/8ABgAA";

#[test]
fn an_earlier_login_whose_import_fails_once_is_imported_later() {
    if !Harness::OpenCode.can_hide_login() {
        return;
    }

    let folders = Folders::new().with_sandbox();
    let imports = format!(
        r#"#!/bin/sh
if [ "$1 $2" = "auth import" ]; then
  if [ ! -e "$XDG_DATA_HOME/opencode/failed" ]; then
    : > "$XDG_DATA_HOME/opencode/failed"
    exit 1
  fi
  echo '{OPENCODE_DATABASE}' | /usr/bin/base64 -d | /bin/gzip -dc > "$XDG_DATA_HOME/opencode/opencode.db"
  exit
fi"#
    );
    let agent = OPENCODE.replace("ON_PROMPT", ":");
    folders.install("opencode", &agent.replacen("#!/bin/sh", &imports, 1));
    let (_, [earlier, login]) = account_of_earlier_version(&folders, "opencode");
    let kept = earlier.join("opencode/auth.json");
    fs::create_dir_all(earlier.join("opencode")).unwrap();
    let key = json!({ "mistral": { "type": "api", "key": "made-up-key" } });
    fs::write(&kept, key.to_string()).unwrap();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);

    let look_again = |client: &mut Client| {
        client.ask(Command::ListHarnesses).unwrap();
        login.join("opencode/opencode.db").exists()
    };
    wait_until(|| look_again(&mut client), |has_moved| *has_moved);

    assert!(login.join("opencode/failed").exists());
    assert!(!kept.exists());
}

#[test]
fn a_person_can_sign_in_anew_if_the_earlier_login_cannot_be_read() {
    if !codex_hides_its_login() {
        return;
    }

    let folders = Folders::new().with_sandbox();
    let (account, [earlier, login]) = earlier_login(&folders);
    fs::remove_file(earlier.join("auth.json")).unwrap();
    fs::create_dir(earlier.join("auth.json")).unwrap();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);

    let signs_in = Command::StartSignIn(codex_login_in_sandbox(account));
    client.ask(signs_in).unwrap();
    wait_until_signed_in(&mut client);

    assert!(login.join("auth.json").is_file());
    client.ask(Command::ListHarnesses).unwrap();
    let chat = client.start_chat_on_route();
    send(&mut client, chat, "work");
    let transcript = client.follow_until(chat, |it| ended_turns(it) == 1);
    assert_eq!(transcript.spoken(), "codex-sandboxed:1;");
}

/// A Claude Code that is signed in wherever its login folder holds `.credentials.json`.
fn claude_code(on_prompt: &str) -> String {
    let login = "${CLAUDE_SECURESTORAGE_CONFIG_DIR:-$CLAUDE_CONFIG_DIR}/.credentials.json";
    agent_that_signs_out()
        .replace(NAMES_ITS_LOGIN, on_prompt)
        .replace(r#""$1 $2" = "cli login""#, r#""$*" = "--cli auth login""#)
        .replace(r#""$1 $2" = "cli logout""#, r#""$*" = "--cli auth logout""#)
        .replace("$login/auth.json", login)
        .replace("$CODEX_HOME/auth.json", login)
        .replace("CODEX_HOME", "CLAUDE_CONFIG_DIR")
}

/// `NAMES_ITS_LOGIN`, with the session where Claude Code keeps it.
fn names_its_claude_folder() -> String {
    NAMES_ITS_LOGIN
        .replace("sessions/2026/12/28", "projects/work")
        .replace("rollout-2026-12-28T09-00-00-s1.jsonl", "s1.jsonl")
}

const CLAUDE_LOGIN: &str = r#"{"claudeAiOauth":{"refreshToken":"made-up-refresh"}}"#;
/// What Claude Code remembers in its own folder, with the account that it used first.
const CLAUDE_STATE: &str = r#"{"mcpServers":{"tools":{}},"oauthAccount":{"accountUuid":"first"}}"#;
const CLAUDE_STATE_WITHOUT_ACCOUNT: &str = r#"{"mcpServers":{"tools":{}}}"#;

/// The only account of a route, the folder where chats of an earlier version kept its login
/// and their sessions, and the folder where the login belongs now, with a login.
fn claude_account(folders: &Folders) -> (AccountId, [PathBuf; 2]) {
    let (account, [earlier, _]) = account_of_earlier_version(folders, "claude");
    let shared = earlier.with_file_name(format!("{account}-shared-sandboxed"));
    write_claude_login(&shared.join("login"), CLAUDE_LOGIN);
    (account, [earlier, shared])
}

fn write_claude_login(folder: &Path, login: &str) {
    let mut private = DirBuilder::new();
    private.recursive(true).mode(0o700).create(folder).unwrap();
    fs::write(folder.join(".credentials.json"), login).unwrap();
}

/// What Claude Code keeps beside its login, some of it named by a process ID that two chats
/// can have at once.
const KEPT_BY_CLAUDE: [&str; 8] = [
    "projects/work/s1.jsonl",
    "shell-snapshots/18.sh",
    "session-env/18",
    "sessions/18.json",
    "skills/left/SKILL.md",
    "plugins/left",
    "rm-guard/rm",
    "settings.json",
];

/// `access` and `test -w` say nothing about Landlock, so it opens every file.
#[test]
fn claude_chats_of_an_account_share_only_its_login() {
    let folders = Folders::new().with_sandbox();
    let leaves_and_looks = r#"answer '"messageId":"m1"'
      state '"running"'
      shared=$CLAUDE_SECURESTORAGE_CONFIG_DIR
      sees=
      for name in KEPT; do
        own="$login/$name"
        /bin/mkdir -p "${own%/*}"
        [ -e "$own" ] || echo "$login" > "$own"
        [ "$(/bin/cat "$own")" = "$login" ] || sees="$sees,has $name"
        (exec 3<"$own" 4>>"$own") 2>/dev/null || sees="$sees,lost $name"
      done
      case $line in
        *"look at "*)
          other=${line#*look at }
          other=${other%% now*}
          chat=${other%/*}
          for name in KEPT; do
            (exec 3<"$other/$name") 2>/dev/null && sees="$sees,reads $name"
            (exec 3>>"$other/$name") 2>/dev/null && sees="$sees,changes $name"
          done
          /bin/ls "${chat%/*}" 2>/dev/null | /bin/grep -q "${chat##*/}" && sees="$sees,chat"
          /bin/grep -q made-up-renewed "$shared/.credentials.json" && sees="$sees,renewal" ;;
        *)
          (echo planted > "$shared/../settings.json") 2>/dev/null
          echo made-up-renewed > "$shared/new"
          /bin/mv "$shared/new" "$shared/.credentials.json"
          /bin/chmod 755 "$shared" ;;
      esac
      say "sees:$sees;"
      state '"idle","stopReason":"end_turn"'"#;
    let leaves_and_looks = leaves_and_looks.replace("KEPT", &KEPT_BY_CLAUDE.join(" "));
    folders.install("claude-agent-acp", &claude_code(&leaves_and_looks));
    let (_, [_, shared]) = claude_account(&folders);
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    client.ask(Command::ListHarnesses).unwrap();
    let chats = [(); 2].map(|()| client.start_chat_on_route());
    let [of_first, of_second] = chats.map(|chat| {
        let of_chat = folders.data().join("harnesses").join(chat.to_string());
        of_chat.join("claude-sandboxed")
    });
    let [first, second] = chats;

    send(&mut client, first, "work");
    client.follow_until(first, |it| ended_turns(it) == 1);
    let looks = format!("look at {} now", of_first.display());
    send(&mut client, second, &looks);
    let of_the_second = client.follow_until(second, |it| ended_turns(it) == 1);
    let looks = format!("look at {} now", of_second.display());
    send(&mut client, first, &looks);
    let of_the_first = client.follow_until(first, |it| ended_turns(it) == 2);

    assert_eq!(of_the_second.spoken(), "sees:,renewal;");
    let mode = fs::metadata(shared.join("login")).unwrap().permissions();
    assert_eq!(mode.mode() & 0o777, 0o700);
    assert_eq!(of_the_first.spoken(), "sees:;sees:,renewal;");
    for transcript in [of_the_first, of_the_second] {
        assert!(matches!(&starts(&transcript)[..], [start] if start.sandboxed));
    }

    for folder in [of_first, of_second] {
        for name in KEPT_BY_CLAUDE {
            let kept = fs::read_to_string(folder.join(name)).unwrap();
            assert_eq!(kept.trim(), folder.to_str().unwrap(), "{name}");
        }
    }

    let settings = fs::read_to_string(shared.join("settings.json")).unwrap_or_default();
    assert!(!settings.contains("planted"));
}

#[test]
fn a_claude_session_stays_out_of_reach_when_its_chat_changes_account() {
    let folders = Folders::new().with_sandbox();
    let is_used_up = r#"case $line in
        *"go on"*)
          if /bin/grep -q used-up "$CLAUDE_SECURESTORAGE_CONFIG_DIR/.credentials.json"; then
            answer '"messageId":"m1"'
            state '"running"'
            state '"idle","stopReason":"error","error":{"code":-32003,"message":"Limit reached"}'
            continue
          fi ;;
        *"look at "*)
          other=${line#*look at }
          (exec 3<"${other%% now*}") 2>/dev/null && say "reads it;" ;;
      esac
      "#;
    let agent = claude_code(&format!("{is_used_up}{}", names_its_claude_folder()));
    folders.install("claude-agent-acp", &agent);
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let accounts = route_through(&mut client, &["claude", "claude"]);
    let logins = folders.data().join("logins");
    for (account, login) in [
        (accounts[0], CLAUDE_LOGIN.replace("made-up", "used-up")),
        (accounts[1], CLAUDE_LOGIN.to_owned()),
    ] {
        let folder = logins.join(format!("{account}-shared-sandboxed/login"));
        write_claude_login(&folder, &login);
    }

    client.ask(Command::ListHarnesses).unwrap();
    let chat = client.start_chat_on_route();
    send(&mut client, chat, "work");
    client.follow_until(chat, |it| ended_turns(it) == 1);
    let of_chat = folders.data().join("harnesses").join(chat.to_string());
    let state = of_chat.join("claude-sandboxed/.claude.json");
    fs::write(&state, CLAUDE_STATE).unwrap();

    send(&mut client, chat, "go on");

    let transcript = client.follow_until(chat, |it| ended_turns(it) == 2);
    let used = starts(&transcript).into_iter().map(|start| start.account);
    assert!(used.eq(accounts.iter().copied().map(Some)));
    assert_eq!(
        transcript.spoken(),
        "claude-sandboxed:1;claude-sandboxed:2;"
    );
    let state = fs::read_to_string(state).unwrap();
    assert_eq!(state, CLAUDE_STATE_WITHOUT_ACCOUNT);
    let session = of_chat.join("claude-sandboxed/projects/work/s1.jsonl");
    assert!(session.exists());
    let copies = Program::new("find")
        .arg(logins)
        .args(["-name", "*.jsonl"])
        .output();
    assert_eq!(String::from_utf8(copies.unwrap().stdout).unwrap(), "");

    let other = client.start_chat_on_route();
    let looks = format!("look at {} now", session.display());
    send(&mut client, other, &looks);
    let transcript = client.follow_until(other, |it| ended_turns(it) == 1);
    assert_eq!(starts(&transcript)[0].account, Some(accounts[1]));
    assert_eq!(transcript.spoken(), "claude-sandboxed:1;");
}

#[test]
fn a_session_of_an_earlier_version_moves_only_to_its_claude_chat() {
    let folders = Folders::new().with_sandbox();
    folders.install("claude-agent-acp", &claude_code(&names_its_claude_folder()));
    let (_, [earlier, shared]) = claude_account(&folders);
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    client.ask(Command::ListHarnesses).unwrap();
    let chat = client.start_chat_on_route();
    send(&mut client, chat, "work");
    client.follow_until(chat, |it| ended_turns(it) == 1);
    server.kill();
    folders.kill_agents();
    let of_chat = folders.data().join("harnesses").join(chat.to_string());
    let of_chat = of_chat.join("claude-sandboxed");
    let sessions = of_chat.join("projects/work");
    fs::remove_dir_all(&shared).unwrap();
    let with_a_key = CLAUDE_LOGIN.replacen('{', r#"{"mcpOAuth":"left by a chat","#, 1);
    write_claude_login(&earlier, &with_a_key);
    fs::rename(of_chat.join("projects"), earlier.join("projects")).unwrap();
    fs::write(earlier.join("projects/work/s2.jsonl"), "another chat").unwrap();
    fs::write(earlier.join("settings.json"), "left by a chat").unwrap();
    fs::create_dir_all(&sessions).unwrap();
    fs::write(sessions.join("s1.jsonl"), "cut").unwrap();
    let state = of_chat.join(".claude.json");
    fs::write(&state, CLAUDE_STATE).unwrap();
    let agent_folder = folders.data().join("agents").join(chat.to_string());
    let used = earlier.to_str().unwrap();
    fs::write(agent_folder.join("login-claude"), used).unwrap();

    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    prompt(&mut client, chat, "go on");

    let transcript = client.follow_until(chat, |it| ended_turns(it) == 2);
    assert_eq!(
        transcript.spoken(),
        "claude-sandboxed:1;claude-sandboxed:2;"
    );
    let state = fs::read_to_string(state).unwrap();
    assert_eq!(state, CLAUDE_STATE_WITHOUT_ACCOUNT);
    assert!(!sessions.join("s2.jsonl").exists());
    assert!(earlier.join("projects/work/s2.jsonl").exists());
    let settings = fs::read_to_string(of_chat.join("settings.json")).unwrap_or_default();
    assert!(!settings.contains("left by a chat"));
    let moved = fs::read_to_string(shared.join("login/.credentials.json")).unwrap();
    assert_eq!(moved.trim(), CLAUDE_LOGIN);
    assert!(!earlier.join(".credentials.json").exists());
}

#[test]
fn a_claude_chat_in_a_turn_keeps_its_session_and_its_login_through_an_update() {
    let folders = Folders::new().with_sandbox();
    let in_turn = r#""state":"running""#;
    let renewed = CLAUDE_LOGIN.replace("made-up-refresh", "made-up-renewed");
    let waits = format!(
        r#"state '"running"'
      case $line in *"wait for me"*)
        while [ ! -e "$HOME/go" ]; do /bin/sleep 0.05; done
        case $line in *"then renew"*)
          echo '{renewed}' > "$login/new"
          /bin/mv "$login/new" "$login/.credentials.json" ;;
        esac ;;
      esac"#
    );
    let agent = names_its_claude_folder().replacen(r#"state '"running"'"#, &waits, 1);
    folders.install("claude-agent-acp", &claude_code(&agent));
    let (account, [earlier, shared]) = claude_account(&folders);
    let login = shared.join("login/.credentials.json");
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    client.ask(Command::ListHarnesses).unwrap();
    let first = client.start_chat_on_route();
    send(&mut client, first, "wait for me");
    folders.wait_until_agent_wrote(first, in_turn);
    server.kill();
    write_claude_login(&earlier, CLAUDE_LOGIN);
    fs::remove_file(&login).unwrap();
    let agent_folder = folders.data().join("agents").join(first.to_string());
    let used = earlier.to_str().unwrap();
    fs::write(agent_folder.join("login-claude"), used).unwrap();

    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    client.ask(Command::ListHarnesses).unwrap();
    let in_old_folder = client.start_chat_on_route();
    prompt(&mut client, in_old_folder, "wait for me, then renew");
    folders.wait_until_agent_wrote(in_old_folder, in_turn);
    server.kill();

    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    client.ask(Command::ListHarnesses).unwrap();
    assert!(earlier.join(".credentials.json").exists());
    assert!(!login.exists());

    let answers_meanwhile = client.start_chat_on_route();
    send(&mut client, answers_meanwhile, "hello");
    send(&mut client, answers_meanwhile, "hello again");
    let transcript = client.follow_until(answers_meanwhile, |it| ended_turns(it) == 2);
    let expected = format!("{account}-sandboxed:1;{account}-sandboxed:2;");
    assert_eq!(transcript.spoken(), expected);
    let missing = transcript.pick(|event| match event {
        Event::NotEnforced(missing) => Some(missing.detail),
        _ => None,
    });
    assert!(
        matches!(&missing[..], [detail] if detail.contains("can read other chats of its account")),
        "{missing:?}"
    );

    fs::write(folders.home().join("go"), "").unwrap();
    client.follow_until(first, |it| ended_turns(it) == 1);
    client.follow_until(in_old_folder, |it| ended_turns(it) == 1);

    let look_again = |client: &mut Client| {
        client.ask(Command::ListHarnesses).unwrap();
        login.exists()
    };
    wait_until(|| look_again(&mut client), |has_moved| *has_moved);
    let kept = fs::read_to_string(&login).unwrap();
    assert!(kept.contains("made-up-renewed"));
    assert!(!earlier.join(".credentials.json").exists());

    send(&mut client, in_old_folder, "go on");
    let transcript = client.follow_until(in_old_folder, |it| ended_turns(it) == 2);
    let expected = format!("{account}-sandboxed:3;claude-sandboxed:4;");
    assert_eq!(transcript.spoken(), expected);
    let of_chat = folders.data().join("harnesses");
    let of_chat = of_chat.join(in_old_folder.to_string());
    let session = of_chat.join("claude-sandboxed/projects/work/s1.jsonl");
    assert!(session.exists());
}

#[test]
fn a_sign_in_to_claude_reaches_the_chats_of_its_account() {
    for is_in_terminal in [false, true] {
        let folders = Folders::new().with_sandbox();
        folders.install("claude-agent-acp", &claude_code(FINISHES));
        let (account, [_, shared]) = claude_account(&folders);
        let file = shared.join("login/.credentials.json");
        fs::remove_file(&file).unwrap();
        let server = Server::start(&folders);
        let mut client = server.connect();
        client.wait_at_most(WITHIN);
        let login = Login {
            harness: HarnessId::new("claude"),
            ..codex_login_in_sandbox(account)
        };

        if is_in_terminal {
            let Reply::Harnesses(found) = client.ask(Command::ListHarnesses).unwrap() else {
                panic!("not a list of agents");
            };
            let mut sandboxed = found.iter().filter(|it| it.sandboxed);
            let found = sandboxed.find(|it| it.account == Some(account));
            let HarnessState::SignedOut { command } = &found.unwrap().state else {
                panic!("nobody has signed in yet");
            };
            let signed_in = Program::new("/bin/sh").args(["-c", command]).status();
            assert!(signed_in.unwrap().success(), "{command}");
        } else {
            client.ask(Command::StartSignIn(login)).unwrap();
            wait_until_signed_in(&mut client);
        }

        assert!(file.exists());
        assert!(!shared.join(".credentials.json").exists());
        client.ask(Command::ListHarnesses).unwrap();
        let chat = client.start_chat_on_route();
        send(&mut client, chat, "work");
        let transcript = client.follow_until(chat, |it| ended_turns(it) == 1);
        assert_eq!(transcript.spoken(), "done");
    }
}

#[test]
fn signing_out_of_claude_removes_its_login_everywhere() {
    let folders = Folders::new().with_sandbox();
    folders.install("claude-agent-acp", &claude_code(FINISHES));
    let (account, [earlier, shared]) = claude_account(&folders);
    write_claude_login(&earlier, CLAUDE_LOGIN);
    fs::write(shared.with_extension("moved"), "").unwrap();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    client.ask(Command::ListHarnesses).unwrap();
    let chat = client.start_chat_on_route();
    send(&mut client, chat, "work");
    client.follow_until(chat, |it| ended_turns(it) == 1);
    let signs_out = Command::SignOut(Login {
        harness: HarnessId::new("claude"),
        ..codex_login_in_sandbox(account)
    });

    let refused = client.ask(signs_out.clone());

    assert_eq!(reason(refused), ErrorReason::Conflict);
    assert!(shared.join("login/.credentials.json").exists());

    client.ask(Command::DeleteChat { chat }).unwrap();
    client.ask(signs_out).unwrap();
    for folder in [earlier, shared.join("login")] {
        assert!(!folder.join(".credentials.json").exists());
    }
}

#[test]
fn deleting_a_claude_chat_deletes_its_folder_and_nothing_else() {
    let folders = Folders::new().with_sandbox();
    let leaves_links = r#"case $line in
        *"link to "*)
          target=${line#*link to }
          /bin/ln -s "$CLAUDE_SECURESTORAGE_CONFIG_DIR" "$login/shared-login"
          /bin/ln -s "${target%% now*}" "$login/elsewhere"
          /bin/mkdir -p "$login/closed/inside"
          /bin/chmod 555 "$login/closed"
          /bin/chmod 000 "$login/closed/inside" ;;
      esac
      "#;
    let agent = claude_code(&format!("{leaves_links}{}", names_its_claude_folder()));
    folders.install("claude-agent-acp", &agent);
    let (_, [_, shared]) = claude_account(&folders);
    let elsewhere = folders.home().join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    fs::write(elsewhere.join("file"), "made by the test").unwrap();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    client.ask(Command::ListHarnesses).unwrap();
    let [first, second] = [(); 2].map(|()| client.start_chat_on_route());
    let links = format!("link to {} now", elsewhere.display());
    send(&mut client, first, &links);
    client.follow_until(first, |it| ended_turns(it) == 1);
    send(&mut client, second, "work");
    client.follow_until(second, |it| ended_turns(it) == 1);
    let [of_first, of_second] =
        [first, second].map(|chat| folders.data().join("harnesses").join(chat.to_string()));
    let own = of_first.join("claude-sandboxed");
    for (link, file) in [("shared-login", ".credentials.json"), ("elsewhere", "file")] {
        assert!(own.join(link).is_symlink(), "{link}");
        assert!(own.join(link).join(file).exists(), "{link}");
    }

    assert!(own.join("closed").exists());

    client.ask(Command::DeleteChat { chat: first }).unwrap();

    assert!(!of_first.exists());
    let login = fs::read_to_string(shared.join("login/.credentials.json")).unwrap();
    assert_eq!(login, CLAUDE_LOGIN);
    let file = fs::read_to_string(elsewhere.join("file")).unwrap();
    assert_eq!(file, "made by the test");
    let session = of_second.join("claude-sandboxed/projects/work/s1.jsonl");
    assert!(session.exists());
    send(&mut client, second, "go on");
    let transcript = client.follow_until(second, |it| ended_turns(it) == 2);
    assert_eq!(
        transcript.spoken(),
        "claude-sandboxed:1;claude-sandboxed:2;"
    );
}

#[test]
fn the_token_of_a_login_is_printed_alone_and_never_through_a_link() {
    let folders = tempfile::tempdir().unwrap();
    let (login, planted) = (folders.path().join("login"), folders.path().join("planted"));
    sign_in(&login);
    fs::create_dir(&planted).unwrap();
    symlink(login.join("auth.json"), planted.join("auth.json")).unwrap();
    let ask = |login: &Path| {
        let mut asked = Program::new(env!("CARGO_BIN_EXE_runtime_server"));
        asked.args(["login-token", "codex"]).arg(login);
        asked.arg("https://chatgpt.com");
        asked.env_clear().output().unwrap()
    };

    let told = ask(&login);
    let refused = ask(&planted);

    assert!(told.status.success());
    assert_eq!(told.stdout, b"made-up-access");
    assert!(told.stderr.is_empty());
    assert!(!refused.status.success());
    let said = [refused.stdout, refused.stderr].concat();
    assert!(!String::from_utf8_lossy(&said).contains("made-up"));
}

#[test]
fn a_request_with_a_login_that_has_ended_gets_the_renewed_token() {
    let folders = tempfile::tempdir().unwrap();
    let login = folders.path().join("login");
    sign_in(&login);
    let ended = CODEX_LOGIN.replace("2099", "2020");
    fs::write(login.join("auth.json"), ended).unwrap();
    let mut asked = Program::new(env!("CARGO_BIN_EXE_runtime_server"));
    asked.args(["login-token", "codex"]).arg(&login);
    asked.arg("https://chatgpt.com").env_clear();
    let asked = asked.stdout(Stdio::piped()).spawn().unwrap();

    let renewed = CODEX_LOGIN.replace("made-up-access", "made-up-renewed");
    fs::write(login.join("auth.new"), renewed).unwrap();
    fs::rename(login.join("auth.new"), login.join("auth.json")).unwrap();

    let told = asked.wait_with_output().unwrap();
    assert!(told.status.success());
    assert_eq!(told.stdout, b"made-up-renewed");
}

/// `agent_with_logins`, which can also renew its login. It counts how often it did.
fn agent_that_renews() -> String {
    let renewed = CODEX_LOGIN.replace("made-up-access", "made-up-renewed");
    let renews = format!(
        r#"#!/bin/sh
if [ "$1 $2" = "cli app-server" ]; then
  while read -r line; do
    case "$line" in
      *'"initialize"'*) echo '{{"jsonrpc":"2.0","id":"initialize","result":{{}}}}' ;;
      *'"account/read"'*)
        echo renewed >> "$CODEX_HOME/renewals"
        echo '{renewed}' > "$CODEX_HOME/auth.json"
        echo '{{"jsonrpc":"2.0","id":"account/read","result":{{}}}}' ;;
    esac
  done
  exit
fi"#
    );
    agent_with_logins().replacen("#!/bin/sh", &renews, 1)
}

#[test]
fn a_login_that_ends_while_its_chat_is_idle_is_renewed_within_seconds() {
    if !codex_hides_its_login() {
        return;
    }

    let folders = Folders::new().with_sandbox();
    folders.install("codex-acp", &agent_that_renews());
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let account = route_through(&mut client, &["codex"])[0];
    let login = folders.data().join("logins").join(sandboxed_login(account));
    sign_in(&login);
    client.ask(Command::ListHarnesses).unwrap();
    let chat = client.start_chat_on_route();
    send(&mut client, chat, "work");
    client.follow_until(chat, |it| ended_turns(it) == 1);
    let kept = || fs::read_to_string(login.join("auth.json")).unwrap();
    assert!(!kept().contains("made-up-renewed"));

    let ended = CODEX_LOGIN.replace("2099", "2020");
    fs::write(login.join("auth.json"), ended).unwrap();

    wait_until(
        || kept().contains("made-up-renewed"),
        |is_renewed| *is_renewed,
    );
}

#[test]
fn a_login_that_has_ended_is_tried_once_at_a_time_for_all_its_chats() {
    if !codex_hides_its_login() {
        return;
    }

    let folders = Folders::new().with_sandbox();
    let renews = r#"echo renewed >> "$CODEX_HOME/renewals""#;
    let fails = r#"/bin/date +%s >> "$CODEX_HOME/tries""#;
    let fails_to_renew = agent_that_renews()
        .replace(renews, fails)
        .replace("made-up-renewed", "made-up-ended")
        .replace("2099", "2020");
    folders.install("codex-acp", &fails_to_renew);
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let account = route_through(&mut client, &["codex"])[0];
    let login = folders.data().join("logins").join(sandboxed_login(account));
    sign_in(&login);
    client.ask(Command::ListHarnesses).unwrap();
    for _ in 0..3 {
        let chat = client.start_chat_on_route();
        send(&mut client, chat, "work");
        client.follow_until(chat, |it| ended_turns(it) == 1);
    }

    let ended = CODEX_LOGIN
        .replace("made-up-access", "made-up-ended")
        .replace("2099", "2020");
    fs::write(login.join("auth.json"), ended).unwrap();

    let read_tries = || -> Vec<u64> {
        let tries = fs::read_to_string(login.join("tries")).unwrap_or_default();
        let whole_lines = tries.split_inclusive('\n').filter(|it| it.ends_with('\n'));
        whole_lines.map(|it| it.trim().parse().unwrap()).collect()
    };
    let tried_at = wait_until(read_tries, |tries| tries.len() >= 2);
    assert!(tried_at[1] - tried_at[0] >= 4, "{tried_at:?}");
}

#[test]
fn a_login_that_has_ended_is_renewed_once_before_the_chats_that_need_it_start() {
    if !codex_hides_its_login() {
        return;
    }

    let folders = Folders::new().with_sandbox();
    folders.install("codex-acp", &agent_that_renews());
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let account = route_through(&mut client, &["codex"])[0];
    let login = folders.data().join("logins");
    let login = login.join(format!("{account}-hidden-sandboxed"));
    sign_in(&login);
    client.ask(Command::ListHarnesses).unwrap();
    let ended = CODEX_LOGIN.replace("2099", "2020");
    fs::write(login.join("auth.json"), ended).unwrap();

    let chats = [(); 2].map(|()| {
        let chat = client.start_chat_on_route();
        send(&mut client, chat, "work");
        chat
    });

    for chat in chats {
        let transcript = client.follow_until(chat, |it| ended_turns(it) == 1);
        assert_eq!(transcript.spoken(), "codex-sandboxed:1;");
        let of_chat = folders.data().join("harnesses").join(chat.to_string());
        let placeholders = fs::read_to_string(of_chat.join("codex-sandboxed/auth.json"));
        assert!(!placeholders.unwrap().contains("made-up-renewed"));
    }

    let kept = fs::read_to_string(login.join("auth.json")).unwrap();
    assert!(kept.contains("made-up-renewed"));
    let renewals = fs::read_to_string(login.join("renewals")).unwrap();
    assert_eq!(renewals, "renewed\n");
}

#[test]
fn a_chat_waits_if_its_machine_cannot_set_the_limits_that_a_person_chose() {
    let folders = Folders::new();
    folders.install("acp_mock", &agent(FINISHES));
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let mut limited = isolated();
    limited.limits.memory_megabytes.value = Some(512);
    limited.limits.processes.value = Some(64);
    limit_throwaway_chats(&mut client, &limited);
    let chat = client.start_chat();

    send(&mut client, chat, "work");

    let transcript = client.follow_until(chat, |it| !pauses(it).is_empty());
    let expected = "This chat's policy cannot be enforced here. Limits do not work here.";
    assert_eq!(pauses(&transcript)[0].detail, expected);
    assert!(starts(&transcript).is_empty());
}

#[test]
fn the_policy_that_comes_with_runtime_runs_where_limits_cannot_be_set() {
    let folders = Folders::new();
    folders.install("acp_mock", &agent(FINISHES));
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let chat = client.start_chat();

    send(&mut client, chat, "work");
    client.follow_until(chat, |it| ended_turns(it) == 1);
    send(&mut client, chat, "go on");

    let transcript = client.follow_until(chat, |it| ended_turns(it) == 2);
    let [start] = starts(&transcript).try_into().unwrap();
    assert!(start.sandboxed);
}

#[test]
fn a_chat_that_gets_a_policy_leaves_its_session_behind() {
    let folders = Folders::new().with_sandbox();
    folders.install("codex-acp", &agent_with_logins());
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    free_throwaway_chats(&mut client);
    let account = route_through(&mut client, &["codex"])[0];
    let logins = folders.data().join("logins");
    sign_in(&logins.join(account.to_string()));
    sign_in(&logins.join(sandboxed_login(account)));
    client.ask(Command::ListHarnesses).unwrap();
    let chat = client.start_chat_on_route();
    send(&mut client, chat, "work");
    client.follow_until(chat, |it| ended_turns(it) == 1);

    limit_throwaway_chats(&mut client, &isolated());
    send(&mut client, chat, "go on");

    let transcript = client.follow_until(chat, |it| ended_turns(it) == 2);
    let expected = format!("{account}:1;{}:1;", folder_in_sandbox(account));
    assert_eq!(transcript.spoken(), expected);
}

#[test]
fn a_client_hears_when_machines_come_and_go() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let atlas = Server::start(&at_atlas);
    let orion = Server::start(&at_orion);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    let mut follower = atlas.connect();
    follower.wait_at_most(WITHIN);
    follower.ask(Command::FollowNetwork).unwrap();

    create_network(&mut on_atlas, "atlas");
    wait_for_news(&mut follower, Client::machines, are_online(&["atlas"]));
    join(&mut on_atlas, &mut on_orion, "orion", Role::Worker);
    let both = are_online(&["atlas", "orion"]);
    wait_for_news(&mut follower, Client::machines, both);
    orion.kill();

    wait_for_news(&mut follower, Client::machines, are_online(&["atlas"]));
}

#[test]
fn accounts_are_listed_with_their_logins_on_every_machine() {
    let (at_atlas, at_orion) = (Folders::new().with_sandbox(), Folders::new());
    at_atlas.install("codex-acp", &agent_with_logins());
    let atlas = Server::start(&at_atlas);
    let orion = Server::start(&at_orion);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    create_network(&mut on_atlas, "atlas");
    let orion_id = join(&mut on_atlas, &mut on_orion, "orion", Role::Worker);
    let mut follower = orion.connect();
    follower.wait_at_most(WITHIN);
    follower.ask(Command::FollowNetwork).unwrap();
    let account = codex_account(&mut on_atlas);
    let states = |accounts: &Vec<AccountStatus>, is_on_orion: bool| -> Vec<_> {
        let logins = logins_of(accounts, account).iter();
        let logins = logins.filter(|it| (it.machine == orion_id) == is_on_orion);
        logins.map(|it| (it.sandboxed, it.state)).collect()
    };

    let signed_out = [
        (false, LoginState::SignedOut),
        (true, LoginState::SignedOut),
    ];
    wait_for_news(&mut follower, accounts, |found| {
        let there = states(found, true);
        let is_missing = there.iter().all(|it| it.1 == LoginState::NotInstalled);
        states(found, false) == signed_out && !there.is_empty() && is_missing
    });
    sign_in(&at_atlas.data().join("logins").join(account.to_string()));
    on_atlas.ask(Command::ListHarnesses).unwrap();

    let signed_in = [(false, LoginState::SignedIn), (true, LoginState::SignedOut)];
    wait_for_news(&mut follower, accounts, |found| {
        states(found, false) == signed_in
    });
}

#[test]
fn the_login_of_the_harness_does_not_count_as_a_sign_in_to_its_first_account() {
    let folders = Folders::new().with_sandbox();
    folders.install("codex-acp", &agent_with_logins());
    sign_in(&folders.home().join(".codex"));
    let server = Server::start(&folders);
    let mut client = server.connect();
    let mut follower = server.connect();
    follower.wait_at_most(WITHIN);
    follower.ask(Command::FollowNetwork).unwrap();
    create_network(&mut client, "atlas");
    let account = codex_account(&mut client);
    let are = |free, sandboxed| {
        move |accounts: &Vec<AccountStatus>| {
            let logins = logins_of(accounts, account).iter();
            let states = logins.map(|it| (it.sandboxed, it.state));
            states.eq([(false, free), (true, sandboxed)])
        }
    };
    let own = are(LoginState::HarnessLogin, LoginState::SignedOut);
    wait_for_news(&mut follower, accounts, own);
    let logins = folders.data().join("logins");

    sign_in(&logins.join(sandboxed_login(account)));
    client.ask(Command::ListHarnesses).unwrap();
    let sandboxed = are(LoginState::HarnessLogin, LoginState::SignedIn);
    wait_for_news(&mut follower, accounts, sandboxed);

    sign_in(&logins.join(account.to_string()));
    client.ask(Command::ListHarnesses).unwrap();
    let both = are(LoginState::SignedIn, LoginState::SignedIn);
    wait_for_news(&mut follower, accounts, both);
}

#[test]
fn a_machine_lists_the_usage_that_another_one_read() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    at_atlas.install("acp_mock", &agent(USES_SIXTY_PERCENT));
    let atlas = Server::start(&at_atlas);
    let orion = Server::start(&at_orion);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    create_network(&mut on_atlas, "atlas");
    join(&mut on_atlas, &mut on_orion, "orion", Role::Worker);
    route_through(&mut on_atlas, &["mock"]);
    on_orion.ask(Command::FollowNetwork).unwrap();
    let chat = on_atlas.start_chat_on_route();

    send(&mut on_atlas, chat, "work");

    let listed = wait_for_news(&mut on_orion, accounts, |found| {
        found.iter().any(|account| !account.usage.is_empty())
    });
    assert_eq!(listed[0].usage[0].used, Percent::whole(60));
    assert!(listed[0].usage_read_at.is_some());
}

/// Says how much of its plan is used, and never takes a prompt.
const VIBE_WITH_A_PLAN: &str = r#"#!/bin/sh
while IFS= read -r line; do
  id=${line#*'"id":"'}
  id=${id%%'"'*}
  case $line in
    *'"initialize"'*) result='{"protocolVersion":1,"agentCapabilities":{}}' ;;
    *'"session/new"'*) result='{"sessionId":"s1"}' ;;
    *'"_account/read"'*) result='{"status":"ready","budget":{"usagePercentage":42.5,"resetAt":null,"paygEnabled":false,"windows":[]}}' ;;
    *) continue ;;
  esac
  printf '{"jsonrpc":"2.0","id":"%s","result":%s}\n' "$id" "$result"
done
"#;

#[test]
fn an_account_of_vibe_shows_its_usage_before_any_chat() {
    let folders = Folders::new();
    folders.install("vibe-acp", VIBE_WITH_A_PLAN);
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let account = add_account(&mut client, "vibe");

    client.ask(Command::ListHarnesses).unwrap();

    let listed = accounts(&mut client);
    let listed = listed.iter().find(|it| it.account == account).unwrap();
    let used: Vec<_> = listed.usage.iter().map(|it| it.used).collect();
    assert_eq!(used, [Percent(4250)]);
    assert!(listed.usage_read_at.is_some());
}

#[test]
fn a_chat_goes_on_with_the_next_step_if_an_agent_refuses_its_model() {
    let folders = Folders::new();
    folders.install("acp_mock", &agent_that_refuses_its_model());
    folders.install("codex-acp", &agent(FINISHES));
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let accounts = route_through(&mut client, &["mock", "codex"]);
    let chat = client.start_chat_on_route();

    let message = send(&mut client, chat, "work");
    let transcript = client.follow_until(chat, |it| ended_turns(it) == 1);

    let started = starts(&transcript).into_iter();
    let started: Vec<_> = started.map(|it| (it.account, it.moved)).collect();
    let expected = [
        (Some(accounts[0]), None),
        (Some(accounts[1]), Some(MoveReason::ModelNotOffered)),
    ];
    assert_eq!(started, expected);
    assert_eq!(exits(&transcript), [ExitCause::ModelNotOffered]);
    let accepted = accepted_by_each_agent(&transcript);
    assert_eq!(accepted, [vec![], vec![message]]);
    assert_eq!(transcript.spoken(), "done");
    let states = [ChoiceState::NoLongerOffered, ChoiceState::Available];
    assert_eq!(choices(&mut client), states);

    let other = client.start_chat_on_route();
    send(&mut client, other, "work");
    let transcript = client.follow_until(other, |it| ended_turns(it) == 1);
    assert_eq!(starts(&transcript).len(), 1, "the refusal is remembered");
}

#[test]
fn a_chat_whose_only_model_is_refused_waits_until_its_route_has_another() {
    let folders = Folders::new();
    folders.install("acp_mock", &agent_that_refuses_its_model());
    folders.install("codex-acp", &agent(FINISHES));
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    route_through(&mut client, &["mock"]);
    let chat = client.start_chat_on_route();
    let message = send(&mut client, chat, "work");
    let transcript = client.follow_until(chat, |it| !pauses(it).is_empty());
    let detail = &pauses(&transcript)[0].detail;
    assert!(detail.contains("Login of mock, large"), "{detail}");
    assert_eq!(starts(&transcript).len(), 1);

    let added = add_step(&mut client, "codex");

    let transcript = client.follow_until(chat, |it| ended_turns(it) == 1);
    let started = starts(&transcript);
    assert_eq!(started.len(), 2);
    assert_eq!(started[1].account, Some(added));
    assert_eq!(accepted_by_each_agent(&transcript)[1], [message]);
}

#[test]
fn an_idle_chat_goes_on_with_its_new_route_and_keeps_its_history() {
    let folders = Folders::new();
    folders.install("acp_mock", &agent(&FINISHES.replace("done", "lemons")));
    folders.install("codex-acp", &agent(FINISHES));
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let first = route_through(&mut client, &["mock"])[0];
    let (route, second) = add_route(&mut client, "codex");
    let chat = client.start_chat_on_route();
    send(&mut client, chat, "work");
    client.follow_until(chat, |it| ended_turns(it) == 1);

    let unknown = client.ask(set_route(chat, RouteId::generate()));
    assert_eq!(reason(unknown), ErrorReason::NotAllowed);
    client.ask(set_route(chat, route)).unwrap();
    let message = send(&mut client, chat, "go on");

    let transcript = client.follow_until(chat, |it| {
        accepted_by_each_agent(it).len() == 2 && it.spoken().ends_with("done")
    });
    let started = starts(&transcript).into_iter();
    let started: Vec<_> = started.map(|it| (it.account, it.moved)).collect();
    let expected = [
        (Some(first), None),
        (Some(second), Some(MoveReason::Requested)),
    ];
    assert_eq!(started, expected);
    assert_eq!(accepted_by_each_agent(&transcript)[1], [message]);
    assert!(last_prompt(&transcript).contains("lemons"));
}

#[test]
fn a_turn_ends_on_its_agent_when_the_route_changes_and_the_next_one_uses_the_new_route() {
    let folders = Folders::new();
    folders.install("acp_mock", &agent(NEARLY_FULL_THEN_FINISHES));
    folders.install("codex-acp", &agent(FINISHES));
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    route_through(&mut client, &["mock"]);
    let (route, second) = add_route(&mut client, "codex");
    let chat = client.start_chat_on_route();
    let first_message = send(&mut client, chat, "work");
    client.follow_until(chat, |it| accepted_by_each_agent(it) == [[first_message]]);

    client.ask(set_route(chat, route)).unwrap();
    let second_message = send(&mut client, chat, "go on");
    fs::write(folders.home().join("go"), "").unwrap();

    let transcript = client.follow_until(chat, |it| ended_turns(it) == 2);
    let accepted = accepted_by_each_agent(&transcript);
    assert_eq!(accepted, [[first_message], [second_message]]);
    assert_eq!(starts(&transcript)[1].account, Some(second));
}

#[test]
fn a_chat_that_failed_tries_again_at_once_when_its_route_changes() {
    let folders = Folders::new();
    folders.install("acp_mock", &agent("exit 3"));
    folders.install("codex-acp", &agent(FINISHES));
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    route_through(&mut client, &["mock"]);
    let (route, second) = add_route(&mut client, "codex");
    let chat = client.start_chat_on_route();
    let message = send(&mut client, chat, "work");
    client.follow_until(chat, |it| exits(it) == [ExitCause::Crashed]);

    client.ask(set_route(chat, route)).unwrap();

    let transcript = client.follow_until(chat, |it| ended_turns(it) == 2);
    let accepted = accepted_by_each_agent(&transcript);
    assert_eq!(accepted, [vec![], vec![message]]);
    assert_eq!(starts(&transcript)[1].account, Some(second));
}

#[test]
fn a_route_that_is_chosen_while_a_start_fails_is_tried_at_once() {
    let folders = Folders::new();
    let fails = r#"while [ ! -e "$HOME/go" ]; do /bin/sleep 0.05; done
      exit 3"#;
    folders.install("acp_mock", &agent(FINISHES));
    folders.install("codex-acp", &agent(FINISHES));
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    route_through(&mut client, &["mock"]);
    let (route, second) = add_route(&mut client, "codex");
    let earlier_chat = client.start_chat_on_route();
    send(&mut client, earlier_chat, "work");
    client.follow_until(earlier_chat, |it| ended_turns(it) == 1);

    let cannot_open = agent(FINISHES).replace("session=$line", fails);
    folders.install("acp_mock", &cannot_open);
    let chat = client.start_chat_on_route();
    let message = send(&mut client, chat, "work");
    client.follow_until(chat, |it| starts(it).len() == 1);

    client.ask(set_route(chat, route)).unwrap();
    fs::write(folders.home().join("go"), "").unwrap();

    let is_answered = |it: &Transcript| it.spoken() == "done";
    let transcript = client.follow_until(chat, is_answered);
    assert_eq!(exits(&transcript), [ExitCause::Crashed]);
    let accepted = accepted_by_each_agent(&transcript);
    assert_eq!(accepted, [vec![], vec![message]]);
    assert_eq!(starts(&transcript)[1].account, Some(second));
}

#[test]
fn a_new_route_is_tried_once_the_agent_of_a_failed_turn_has_ended() {
    let folders = Folders::new();
    let fails = r#"answer '"messageId":"m1"'
      state '"running"'
      while [ ! -e "$HOME/go" ]; do /bin/sleep 0.05; done
      state '"idle","stopReason":"error","error":{"code":-32603,"message":"Broken"}'
      while [ ! -e "$HOME/end" ]; do /bin/sleep 0.05; done
      exit 3"#;
    folders.install("acp_mock", &agent(fails));
    folders.install("codex-acp", &agent(FINISHES));
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    route_through(&mut client, &["mock"]);
    let (route, second) = add_route(&mut client, "codex");
    let chat = client.start_chat_on_route();
    let first_message = send(&mut client, chat, "work");
    client.follow_until(chat, |it| accepted_by_each_agent(it) == [[first_message]]);
    client.ask(set_route(chat, route)).unwrap();
    let second_message = send(&mut client, chat, "go on");
    fs::write(folders.home().join("go"), "").unwrap();
    client.wait_for_status(chat, Status::Failed);

    fs::write(folders.home().join("end"), "").unwrap();

    let transcript = client.follow_until(chat, |it| ended_turns(it) == 2);
    let accepted = accepted_by_each_agent(&transcript);
    assert_eq!(accepted, [[first_message], [second_message]]);
    assert_eq!(starts(&transcript)[1].account, Some(second));
}

#[test]
fn a_message_after_a_failed_turn_is_answered_on_the_new_route_of_the_chat() {
    let fails = USED_UP_HALFWAY.replace("-32003", "-32603");
    for (summary_by, is_restarted) in [
        (SummaryBy::CurrentModel, false),
        (SummaryBy::NextModel, false),
        (SummaryBy::NextModel, true),
    ] {
        let folders = Folders::new();
        folders.install("acp_mock", &agent(&fails));
        folders.install("codex-acp", &agent(FINISHES));
        let mut server = Server::start(&folders);
        let mut client = server.connect();
        client.wait_at_most(WITHIN);
        create_network(&mut client, "atlas");
        route_through(&mut client, &["mock"]);
        let handover = Handover {
            summary_by,
            ..Handover::default()
        };
        let handover_id = SettingId::Named("handover".to_owned());
        change(&mut client, handover_id, &handover).unwrap();
        let (route, account) = add_route(&mut client, "codex");
        let chat = client.start_chat_on_route();
        let first = send(&mut client, chat, "work");
        client.follow_until(chat, |it| ended_turns(it) == 1);
        client.wait_for_status(chat, Status::Failed);
        assert!(!folders.agents_at_work().is_empty());

        client.ask(set_route(chat, route)).unwrap();
        if is_restarted {
            server.kill();
            server = Server::start(&folders);
            client = server.connect();
            client.wait_at_most(WITHIN);
        }

        let second = PromptId::generate();
        prompt_is_taken(&mut client, &Server::prompt(chat, second, "go on"));

        let transcript = client.follow_until(chat, |it| ended_turns(it) == 2);
        let accepted = accepted_by_each_agent(&transcript);
        assert_eq!(accepted, [[first], [second]]);
        assert_eq!(starts(&transcript)[1].account, Some(account));
        assert_eq!(exits(&transcript), [ExitCause::Stopped]);
    }
}

#[test]
fn a_message_that_waits_after_a_failed_turn_is_answered_once_the_server_is_back() {
    let folders = Folders::new();
    let fails = USED_UP_HALFWAY.replace("-32003", "-32603");
    let waits = format!(
        "case $line in *'takes over this chat'*)\n      : > \"$HOME/asked\"\n      while [ ! -e \"$HOME/go\" ]; do /bin/sleep 0.05; done ;;\n      esac\n      {fails}"
    );
    folders.install("acp_mock", &agent(&waits));
    folders.install("codex-acp", &agent(FINISHES));
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    route_through(&mut client, &["mock"]);
    let (route, account) = add_route(&mut client, "codex");
    let chat = client.start_chat_on_route();
    let first = send(&mut client, chat, "work");
    client.follow_until(chat, |it| ended_turns(it) == 1);
    client.ask(set_route(chat, route)).unwrap();
    let second = send(&mut client, chat, "go on");
    let asked = folders.home().join("asked");
    wait_until(|| asked.exists(), |exists| *exists);

    server.kill();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    client.wait_for_status(chat, Status::Failed);
    fs::write(folders.home().join("go"), "").unwrap();

    let transcript = client.follow_until(chat, |it| ended_turns(it) == 2);
    let accepted = accepted_by_each_agent(&transcript);
    assert_eq!(accepted, [[first], [second]]);
    assert_eq!(starts(&transcript)[1].account, Some(account));
}

#[test]
fn a_chat_leaves_a_login_that_has_no_usage_left_to_sum_it_up() {
    let folders = Folders::new();
    folders.install("acp_mock", &agent(USED_UP_HALFWAY));
    folders.install("codex-acp", &agent(FINISHES));
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let start = chat_with("mock");
    let chat = start.chat;
    client.ask(Command::StartChat(start)).unwrap();
    let first = send(&mut client, chat, "work");
    client.follow_until(chat, |it| ended_turns(it) == 1);
    let (route, account) = add_route(&mut client, "codex");

    client.ask(set_route(chat, route)).unwrap();
    let second = send(&mut client, chat, "go on");

    let transcript = client.follow_until(chat, |it| ended_turns(it) == 2);
    let accepted = accepted_by_each_agent(&transcript);
    assert_eq!(accepted, [[first], [second]]);
    let accounts: Vec<_> = starts(&transcript).iter().map(|it| it.account).collect();
    assert_eq!(accounts, [None, Some(account)]);
}

#[test]
fn a_chat_that_lost_its_route_waits_for_a_person_to_choose_another() {
    for (is_deleted, is_chosen) in [(true, false), (true, true), (false, false), (false, true)] {
        let folders = Folders::new();
        folders.install("acp_mock", &agent(FINISHES));
        folders.install("codex-acp", &agent(FINISHES));
        let server = Server::start(&folders);
        let mut client = server.connect();
        client.wait_at_most(WITHIN);
        create_network(&mut client, "atlas");
        let old = route_through(&mut client, &["mock"])[0];
        let (route, new) = add_route(&mut client, "codex");
        let default_route = no_group(&mut client).default_route;
        let start = StartChat {
            route: default_route.filter(|_| is_chosen),
            agent: None,
            ..chat_with("mock")
        };
        let chat = start.chat;
        client.ask(Command::StartChat(start)).unwrap();
        let first = send(&mut client, chat, "work");
        client.follow_until(chat, |it| ended_turns(it) == 1);
        assert!(!folders.agents_at_work().is_empty());

        remove_default_route(&mut client, is_deleted);
        let second = send(&mut client, chat, "go on");

        let transcript = client.follow_until(chat, |it| !pauses(it).is_empty());
        let detail = if is_deleted {
            DELETED_ROUTE
        } else {
            LOST_ROUTE
        };
        assert_eq!(pauses(&transcript)[0].detail, detail);
        assert_eq!(accepted_by_each_agent(&transcript), [[first]]);
        wait_until(|| folders.agents_at_work(), Vec::is_empty);

        server.kill();
        let server = Server::start(&folders);
        let mut client = server.connect();
        client.wait_at_most(WITHIN);
        prompt_is_taken(&mut client, &set_route(chat, route));

        let transcript = client.follow_until(chat, |it| ended_turns(it) == 2);
        assert_eq!(accepted_by_each_agent(&transcript), [[first], [second]]);
        let accounts: Vec<_> = starts(&transcript).iter().map(|it| it.account).collect();
        assert_eq!(accounts, [Some(old), Some(new)]);
        assert_eq!(pauses(&transcript).len(), 1);
    }
}

#[test]
fn a_message_that_waits_when_its_route_is_deleted_goes_out_once_on_the_next_route() {
    let folders = Folders::new();
    folders.install("codex-acp", &agent(FINISHES));
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    route_through(&mut client, &[]);
    let (route, account) = add_route(&mut client, "codex");
    let chat = client.start_chat_on_route();
    let message = send(&mut client, chat, "work");
    client.follow_until(chat, |it| !pauses(it).is_empty());

    remove_default_route(&mut client, true);

    let transcript = client.follow_until(chat, |it| pauses(it).len() == 2);
    assert_eq!(pauses(&transcript)[1].detail, DELETED_ROUTE);
    assert_eq!(starts(&transcript), []);

    client.ask(set_route(chat, route)).unwrap();

    let transcript = client.follow_until(chat, |it| ended_turns(it) == 1);
    assert_eq!(accepted_by_each_agent(&transcript), [[message]]);
    assert_eq!(starts(&transcript)[0].account, Some(account));
}

#[test]
fn a_chat_without_routes_waits_until_there_is_one() {
    let folders = Folders::new();
    folders.install("acp_mock", &agent(FINISHES));
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    let chat = client.start_chat_on_route();
    let message = send(&mut client, chat, "work");
    let transcript = client.follow_until(chat, |it| !pauses(it).is_empty());
    assert_eq!(pauses(&transcript)[0].detail, NO_ROUTES);

    create_network(&mut client, "atlas");
    let account = route_through(&mut client, &["mock"])[0];

    let transcript = client.follow_until(chat, |it| ended_turns(it) == 1);
    assert_eq!(accepted_by_each_agent(&transcript), [[message]]);
    assert_eq!(starts(&transcript)[0].account, Some(account));
    let mut reasons = pauses(&transcript).into_iter().map(|it| it.detail);
    assert!(reasons.all(|reason| reason == NO_ROUTES));
}

#[test]
fn a_chat_that_the_control_plane_does_not_add_says_so_after_a_moment_and_starts_no_agent() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    at_orion.install("acp_mock", &agent(FINISHES));
    let atlas = Server::start(&at_atlas);
    let orion = Server::start(&at_orion);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    let chat = on_orion.start_chat_on_route();
    send(&mut on_orion, chat, "work");
    on_orion.follow_until(chat, |it| pauses(it).len() == 1);
    create_network(&mut on_atlas, "atlas");
    join(&mut on_atlas, &mut on_orion, "orion", Role::Viewer);
    let joined = Instant::now();

    let transcript = on_orion.follow_until(chat, |it| pauses(it).len() == 2);

    let waited = joined.elapsed();
    assert!(waited > Duration::from_secs(8), "{waited:?}");
    let reason = &pauses(&transcript)[1].detail;
    assert!(
        reason.contains("only control plane nodes and workers can have chats"),
        "{reason}"
    );
    assert_eq!(starts(&transcript), []);
}

#[test]
fn a_message_that_waits_for_a_route_goes_out_once_when_a_person_chooses_one() {
    let folders = Folders::new();
    folders.install("acp_mock", &agent_that_refuses_its_model());
    folders.install("codex-acp", &agent(FINISHES));
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let without_routes = client.start_chat_on_route();
    let first = send(&mut client, without_routes, "work");
    let transcript = client.follow_until(without_routes, |it| !pauses(it).is_empty());
    assert_eq!(pauses(&transcript)[0].detail, NO_ROUTES);
    let (route, account) = add_route(&mut client, "codex");

    client.ask(set_route(without_routes, route)).unwrap();
    let transcript = client.follow_until(without_routes, |it| ended_turns(it) == 1);
    assert_eq!(accepted_by_each_agent(&transcript), [[first]]);
    assert_eq!(starts(&transcript)[0].account, Some(account));

    route_through(&mut client, &["mock"]);
    let refused = client.start_chat_on_route();
    let second = send(&mut client, refused, "work");
    client.follow_until(refused, |it| !pauses(it).is_empty());

    client.ask(set_route(refused, route)).unwrap();
    let transcript = client.follow_until(refused, |it| ended_turns(it) == 1);
    let accepted = accepted_by_each_agent(&transcript).concat();
    assert_eq!(accepted, [second]);
    assert_eq!(starts(&transcript).last().unwrap().account, Some(account));

    for (chat, before) in [(without_routes, first), (refused, second)] {
        let last = send(&mut client, chat, "go on");
        let transcript = client.follow_until(chat, |it| ended_turns(it) == 2);
        let accepted = accepted_by_each_agent(&transcript).concat();
        assert_eq!(accepted, [before, last], "each message went out once");
    }
}

#[test]
fn a_turn_finishes_when_its_route_is_deleted_and_nothing_starts_after_it() {
    let folders = Folders::new();
    folders.install("acp_mock", &agent(FULL_AFTER_A_STEP));
    folders.install("codex-acp", &agent(FINISHES));
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    route_through(&mut client, &["mock"]);
    let (route, _) = add_route(&mut client, "codex");
    let chat = client.start_chat_on_route();
    let first = send(&mut client, chat, "work");
    client.follow_until(chat, |it| accepted_by_each_agent(it) == [[first]]);

    remove_default_route(&mut client, true);
    fs::write(folders.home().join("go"), "").unwrap();
    let is_step = |event: &Event| match event {
        Event::AcpMessage(it) => it.message.as_str().contains("tool_call_update"),
        _ => false,
    };
    client.follow_until(chat, |it| it.events().iter().any(is_step));
    let second = send(&mut client, chat, "go on");
    fs::write(folders.home().join("end"), "").unwrap();

    let transcript = client.follow_until(chat, |it| !pauses(it).is_empty());
    assert_eq!(pauses(&transcript)[0].detail, DELETED_ROUTE);
    assert_eq!(accepted_by_each_agent(&transcript), [[first]]);
    assert_eq!(ended_turns(&transcript), 1);
    assert_eq!(transcript.spoken(), "done");
    assert_eq!(summaries(&transcript), Vec::<String>::new());

    client.ask(set_route(chat, route)).unwrap();

    let transcript = client.follow_until(chat, |it| ended_turns(it) == 2);
    assert_eq!(accepted_by_each_agent(&transcript), [[first], [second]]);
}

#[test]
fn a_model_counts_only_for_the_login_that_offers_it() {
    let folders = Folders::new();
    folders.install("codex-acp", &agent_with_two_lists());
    folders.install("acp_mock", &agent(FINISHES));
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    client.ask(Command::FollowNetwork).unwrap();
    create_network(&mut client, "atlas");
    let accounts = route_through(&mut client, &["codex", "mock"]);
    let with_policy = [ChoiceState::NoLongerOffered, ChoiceState::Available];
    wait_for_news(&mut client, choices, |states| *states == with_policy);
    let Reply::Routes(routes) = client.ask(Command::ListRoutes).unwrap() else {
        panic!("not a list of routes");
    };
    let only_for = routes[0].choices.iter().map(|it| it.sandboxed);
    assert_eq!(only_for.collect::<Vec<_>>(), [Some(true), None]);
    let chat = client.start_chat_on_route();
    send(&mut client, chat, "work");
    let transcript = client.follow_until(chat, |it| ended_turns(it) == 1);
    let started = starts(&transcript).into_iter().map(|it| it.account);
    assert_eq!(started.collect::<Vec<_>>(), [Some(accounts[1])]);

    free_throwaway_chats(&mut client);

    let without_policy = [ChoiceState::Available, ChoiceState::Available];
    wait_for_news(&mut client, choices, |states| *states == without_policy);
    let chat = client.start_chat_on_route();
    send(&mut client, chat, "work");
    let transcript = client.follow_until(chat, |it| ended_turns(it) == 1);
    let started = starts(&transcript).into_iter().map(|it| it.account);
    assert_eq!(started.collect::<Vec<_>>(), [Some(accounts[0])]);
}

#[test]
fn a_route_says_how_each_of_its_choices_is_doing() {
    let folders = Folders::new();
    folders.install("acp_mock", &agent(NEARLY_FULL_UNTIL_TOLD));
    folders.install("codex-acp", &agent_with_logins());
    folders.install("claude-agent-acp", &agent(FINISHES));
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    client.ask(Command::FollowNetwork).unwrap();
    create_network(&mut client, "atlas");
    route_through(&mut client, &["mock", "codex", "claude", "opencode"]);
    let with_first = |first| {
        move |states: &Vec<ChoiceState>| {
            *states
                == [
                    first,
                    ChoiceState::SignedOut,
                    ChoiceState::Available,
                    ChoiceState::NoMachine,
                ]
        }
    };
    wait_for_news(&mut client, choices, with_first(ChoiceState::Available));
    let chat = client.start_chat_on_route();

    send(&mut client, chat, "work");
    wait_for_news(&mut client, choices, with_first(ChoiceState::InUse));
    fs::write(folders.home().join("go"), "").unwrap();

    wait_for_news(&mut client, choices, with_first(ChoiceState::NearLimit));
}

fn codex_account(client: &mut Client) -> AccountId {
    let account = AccountId::generate();
    let settings = Account {
        name: "Work".to_owned(),
        kind: AccountKind::Subscription {
            harness: HarnessId::new("codex"),
        },
        monthly_limit: None,
    };
    change(client, SettingId::Account(account), &settings).unwrap();
    account
}

fn next_sign_in_event(client: &mut Client) -> SignInEvent {
    loop {
        if let FromServer::SignIn(event) = client.next_message() {
            return event;
        }
    }
}

/// Everything the agent writes until it has written `text`.
fn wait_until_it_writes(client: &mut Client, text: &str) {
    let mut written = String::new();
    while !written.contains(text) {
        match next_sign_in_event(client) {
            SignInEvent::Output(output) => written.push_str(output.expose()),
            SignInEvent::Page(_) => {}
            event => panic!("the sign-in ended: {event:?}"),
        }
    }
}

fn wait_until_signed_in(client: &mut Client) {
    loop {
        match next_sign_in_event(client) {
            SignInEvent::Finished => return,
            SignInEvent::Failed(reason) => panic!("{reason}"),
            _ => {}
        }
    }
}

fn state_of(client: &mut Client, login: &Login, machine: &MachineId) -> Option<LoginState> {
    let accounts = accounts(client);
    let logins = logins_of(&accounts, login.account.unwrap());
    let found = logins
        .iter()
        .find(|it| it.machine == *machine && it.sandboxed == login.sandboxed);
    found.map(|found| found.state)
}

#[test]
fn a_person_signs_in_on_another_machine_and_out_again() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    at_atlas.install("codex-acp", &agent_that_asks_for_a_code());
    let atlas = Server::start(&at_atlas);
    let orion = Server::start(&at_orion);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    create_network(&mut on_atlas, "atlas");
    let atlas_id = on_atlas.machines()[0].machine.clone();
    let orion_id = join(&mut on_atlas, &mut on_orion, "orion", Role::Worker);
    let account = codex_account(&mut on_atlas);
    let login = Login {
        machine: Some(atlas_id.clone()),
        harness: HarnessId::new("codex"),
        account: Some(account),
        sandboxed: false,
    };
    let state = |client: &mut Client| state_of(client, &login, &atlas_id);
    wait_until(
        || state(&mut on_orion),
        |state| *state == Some(LoginState::SignedOut),
    );

    let refused = on_orion.ask(Command::StartSignIn(login.clone()));
    assert_eq!(reason(refused), ErrorReason::NotAllowed);
    let refused = on_orion.ask(Command::SignOut(login.clone()));
    assert_eq!(reason(refused), ErrorReason::NotAllowed);
    let trusted = Machine {
        can_change_settings: true,
        ..machine_settings(&mut on_atlas, &orion_id)
    };
    change(&mut on_atlas, SettingId::Machine(orion_id), &trusted).unwrap();
    on_orion.ask(Command::StartSignIn(login.clone())).unwrap();
    wait_until_it_writes(&mut on_orion, "example.com/device");
    let code = Command::SendSignInInput(Secret::new("made-up-code\r"));
    on_orion.ask(code).unwrap();
    wait_until_signed_in(&mut on_orion);
    wait_until(
        || state(&mut on_orion),
        |state| *state == Some(LoginState::SignedIn),
    );

    on_orion.ask(Command::SignOut(login.clone())).unwrap();

    wait_until(
        || state(&mut on_orion),
        |state| *state == Some(LoginState::SignedOut),
    );
}

#[test]
fn a_sign_in_ends_when_it_is_cancelled_or_its_client_goes() {
    let folders = Folders::new();
    let waits = r#"#!/bin/sh
if [ "$1 $2" = "cli login" ]; then
  trap 'exit' HUP TERM
  /usr/bin/mkfifo "$HOME/held"
  echo "waiting"
  exec /bin/cat "$HOME/held"
fi"#;
    let agent = agent_with_logins().replacen("#!/bin/sh", waits, 1);
    folders.install("codex-acp", &agent);
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    let login = Login {
        machine: None,
        harness: HarnessId::new("codex"),
        account: None,
        sandboxed: false,
    };
    let held = folders.home().join("held");
    let has_reader = |held: &Path| {
        let opened = OpenOptions::new()
            .write(true)
            .custom_flags(OFlags::NONBLOCK.bits() as i32)
            .open(held);
        opened.is_ok()
    };

    client.ask(Command::StartSignIn(login.clone())).unwrap();
    wait_until_it_writes(&mut client, "waiting");
    wait_until(|| has_reader(&held), |has_reader| *has_reader);
    client.ask(Command::CancelSignIn).unwrap();
    wait_until(|| has_reader(&held), |has_reader| !has_reader);
    let late = client.ask(Command::SendSignInInput(Secret::new("late\r")));
    assert_eq!(reason(late), ErrorReason::Conflict);

    fs::remove_file(&held).unwrap();
    client.ask(Command::StartSignIn(login)).unwrap();
    wait_until_it_writes(&mut client, "waiting");
    wait_until(|| has_reader(&held), |has_reader| *has_reader);
    drop(client);

    wait_until(|| has_reader(&held), |has_reader| !has_reader);
}

#[test]
fn a_login_stays_while_the_agent_of_a_chat_uses_it() {
    let folders = Folders::new();
    folders.install("codex-acp", &agent_with_logins());
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    free_throwaway_chats(&mut client);
    let account = route_through(&mut client, &["codex"])[0];
    let file = folders.data().join("logins").join(account.to_string());
    sign_in(&file);
    client.ask(Command::ListHarnesses).unwrap();
    let chat = client.start_chat_on_route();
    send(&mut client, chat, "work");
    client.follow_until(chat, |it| ended_turns(it) == 1);

    let refused = client.ask(Command::SignOut(Login {
        machine: None,
        harness: HarnessId::new("codex"),
        account: Some(account),
        sandboxed: false,
    }));

    assert_eq!(reason(refused), ErrorReason::Conflict);
    assert!(file.join("auth.json").exists());
}

/// An OpenCode that costs something wherever it finds a login or a key, and is free
/// elsewhere. `ON_PROMPT` is its answer to a prompt.
const OPENCODE: &str = r#"#!/bin/sh
answer() { printf '{"jsonrpc":"2.0","id":"%s","result":{%s}}\n' "$id" "$1"; }
say() { printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"%s"}}}}\n' "$1"; }
kind=paid
case $OPENCODE_CONFIG_CONTENT in *'"apiKey":"public"'*) kind=free ;; esac
[ -e "${XDG_DATA_HOME:-$HOME/.local/share}/opencode/auth.json" ] && kind=paid
[ -n "$ANTHROPIC_API_KEY$OPENCODE_API_KEY" ] && kind=paid
while read -r line; do
  id=${line#*'"id":"'}
  id=${id%%'"'*}
  case $line in
    *'"initialize"'*) answer '"protocolVersion":1,"agentCapabilities":{}' ;;
    *'"session/new"'*)
      model='"opencode/'$kind'"'
      options='"configOptions":[{"id":"model","name":"Model","category":"model","type":"select","currentValue":'$model',"options":[{"value":'$model',"name":"opencode/Pickle Free"}]}]'
      answer '"sessionId":"s1",'"$options" ;;
    *'"session/set_config_option"'*) answer "$options" ;;
    *'"session/prompt"'*)
      ON_PROMPT ;;
  esac
done
"#;

fn free_choice() -> RouteStep {
    RouteStep {
        choices: vec![RouteChoice {
            model: ModelId::new("opencode/free"),
            ..choice("opencode", AccountId::OPENCODE_FREE)
        }],
    }
}

fn add_free_models(client: &mut Client) {
    let account = Account {
        name: "OpenCode".to_owned(),
        kind: AccountKind::Free {
            harness: HarnessId::new("opencode"),
        },
        monthly_limit: None,
    };
    change(
        client,
        SettingId::Account(AccountId::OPENCODE_FREE),
        &account,
    )
    .unwrap();
}

/// What the account offers, by ID and name. `refresh` asks it again.
fn offered(client: &mut Client, account: AccountId, refresh: bool) -> Vec<(String, String)> {
    let listed = client.ask(Command::ListModels { account, refresh });
    let Ok(Reply::Models(list)) = listed else {
        panic!("expected models, got {listed:?}");
    };
    let models = list.models.into_iter().flatten();
    models.map(|it| (it.model.to_string(), it.name)).collect()
}

#[test]
fn free_models_never_use_the_login_that_opencode_has_on_the_machine() {
    let folders = Folders::new();
    let replies = r#"say $kind; answer '"stopReason":"end_turn"'"#;
    folders.install("opencode", &OPENCODE.replace("ON_PROMPT", replies));
    let own = folders.home().join(".local/share/opencode");
    fs::create_dir_all(&own).unwrap();
    fs::write(own.join("auth.json"), "made up").unwrap();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");

    let before_it_is_added = offered(&mut client, AccountId::OPENCODE_FREE, false);
    let pickle = ("opencode/free".to_owned(), "Pickle".to_owned());
    assert_eq!(before_it_is_added, [pickle]);

    add_free_models(&mut client);
    use_route(&mut client, vec![free_choice()]);
    let chat = client.start_chat_on_route();
    send(&mut client, chat, "work");
    let transcript = client.follow_until(chat, |it| ended_turns(it) == 1);

    assert_eq!(transcript.spoken(), "free");
    let has_ended = |states: &Vec<_>| *states == [ChoiceState::Available];
    wait_until(|| choices(&mut client), has_ended);
}

#[test]
fn free_models_need_no_sign_in() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut client = server.connect();
    create_network(&mut client, "atlas");
    add_free_models(&mut client);

    let refused = client.ask(Command::StartSignIn(Login {
        machine: None,
        harness: HarnessId::new("opencode"),
        account: Some(AccountId::OPENCODE_FREE),
        sandboxed: false,
    }));

    assert_eq!(reason(refused), ErrorReason::InvalidRequest);
}

#[test]
fn a_chat_goes_on_with_the_next_step_if_free_usage_is_used_up() {
    let folders = Folders::new();
    let refuses = r#"printf '{"jsonrpc":"2.0","id":"%s","error":{"code":-32603,"message":"Free usage exceeded, subscribe to Go"}}\n' "$id""#;
    folders.install("opencode", &OPENCODE.replace("ON_PROMPT", refuses));
    folders.install("codex-acp", &agent(FINISHES));
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    add_free_models(&mut client);
    let codex = add_account(&mut client, "codex");
    let next = RouteStep {
        choices: vec![choice("codex", codex)],
    };
    use_route(&mut client, vec![free_choice(), next]);
    let chat = client.start_chat_on_route();

    send(&mut client, chat, "work");
    let transcript = client.follow_until(chat, |it| it.spoken().ends_with("done"));

    let started = starts(&transcript).into_iter();
    let started: Vec<_> = started.map(|it| (it.account, it.moved)).collect();
    let expected = [
        (Some(AccountId::OPENCODE_FREE), None),
        (Some(codex), Some(MoveReason::UsageLimit)),
    ];
    assert_eq!(started, expected);
    assert_eq!(choices(&mut client)[0], ChoiceState::UsedUp);
}

#[test]
fn a_saved_model_is_tried_and_left_for_the_next_step_if_it_is_refused() {
    let folders = Folders::new();
    folders.install("claude-agent-acp", &agent(FINISHES));
    folders.install("codex-acp", &agent(FINISHES));
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let accounts = route_through(&mut client, &["claude", "codex"]);
    client.ask(Command::ListHarnesses).unwrap();
    assert_eq!(offered(&mut client, accounts[0], true).len(), 1);

    let shorter = agent(FINISHES).replace("large", "small");
    folders.install("claude-agent-acp", &shorter);
    assert_eq!(offered(&mut client, accounts[0], true).len(), 2);
    client.ask(Command::ListHarnesses).unwrap();
    let states = [ChoiceState::NotConfirmed, ChoiceState::Available];
    assert_eq!(choices(&mut client), states);

    let chat = client.start_chat_on_route();
    send(&mut client, chat, "work");
    let transcript = client.follow_until(chat, |it| ended_turns(it) == 1);

    let started = starts(&transcript).into_iter();
    let started: Vec<_> = started.map(|it| (it.account, it.moved)).collect();
    let expected = [
        (Some(accounts[0]), None),
        (Some(accounts[1]), Some(MoveReason::ModelNotOffered)),
    ];
    assert_eq!(started, expected);
    let states = [ChoiceState::NoLongerOffered, ChoiceState::Available];
    assert_eq!(choices(&mut client), states);
}
