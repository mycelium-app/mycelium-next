#![allow(clippy::unwrap_used)]

#[path = "../../runtime_proxy/tests/git/internet.rs"]
#[allow(dead_code)]
mod internet;
#[path = "../../runtime_proxy/tests/bao/openbao.rs"]
#[allow(dead_code)]
mod openbao;
mod server;

use std::{
    collections::BTreeMap,
    fs::{self, Permissions},
    net::TcpListener,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, Command as Program, Stdio},
};

use runtime_protocol::{
    bao::{self, Action, BAO_TOOLS, BaoRules, BaoTool, BaoTools, RecordedAction, ToolStatus},
    command::{Command, CommandError, ErrorReason, Reply, SecretChange, StartChat},
    git::{self, ActionFilter, GitRules, GitToolNames, ToolState},
    id::{BaoToolId, ChatId, GitToolId, GroupId},
    log::{ChatFolder, Event},
    mcp::{CallPages, GroupFilter, Outcome, Secret},
    settings::{FolderUse, Group, Role, Rule, SettingId},
};
use tokio::runtime::Runtime;

use crate::{
    internet::{ADDRESS, TOKEN},
    openbao::{BAO, BAO_TOKEN, COLOUR, Known, OpenBao},
    server::{
        Client, Folders, Server,
        agent::agent,
        git::{name_tool, save, set_token, tool as git_tool},
        network::{
            WITHIN, answer_next, change, create_network, finished_turns, join, no_group, prompt,
            settings, start_in, wait_until,
        },
        policy::{free_throwaway_chats, isolated, limit_throwaway_chats},
    },
};

const OTHER: &str = "https://other.example.com";
const SIGNING: &str = "made-up-signing-0123456789";
const PLACEHOLDER: &str = "not-a-token-runtime-adds-it";

/// Runs what the prompt says with the shell, and says what it printed.
fn works_with_bao() -> String {
    agent(
        r#"answer '"messageId":"m1"'
      state '"running"'
      work=${line##*'"text":"'}
      work=${work%%'"'*}
      say "$(eval "$work" 2>&1 | /usr/bin/tr -d '"\\\n\t');"
      state '"idle","stopReason":"end_turn"'"#,
    )
}

/// Folders whose proxy reaches the pretend OpenBao.
fn with_openbao(openbao: &OpenBao) -> Folders {
    let authority = openbao.folder.path().join("authority.pem");
    with_proxy_that(
        &format!("export HTTPS_PROXY=http://127.0.0.1:{}", openbao.port),
        &authority,
    )
}

/// Folders whose proxy does this first, and trusts the servers of this authority.
fn with_proxy_that(first: &str, authority: &Path) -> Folders {
    let mut folders = Folders::with_proxy();
    let script = format!(
        "#!/bin/sh\nunset no_proxy NO_PROXY\n{first}\nexport SSL_CERT_FILE='{}'\nexec '{}' \"$@\"\n",
        authority.display(),
        folders.proxy().display(),
    );
    folders.install("runtime_proxy", &script);
    folders.set_proxy(folders.home().join("bin/runtime_proxy"));
    folders
}

fn rules(read: Rule, write: Rule, delete: Rule) -> BaoRules {
    BaoRules {
        read,
        write,
        delete,
    }
}

fn tool(name: &str, no_group_rules: BaoRules) -> BaoTool {
    BaoTool {
        name: name.to_owned(),
        address: BAO.to_owned(),
        rules: BTreeMap::new(),
        no_group_rules,
    }
}

fn tools_id() -> SettingId {
    SettingId::Named(BAO_TOOLS.to_owned())
}

fn save_tools(
    client: &mut Client,
    tools: impl IntoIterator<Item = (BaoToolId, BaoTool)>,
) -> Result<Reply, CommandError> {
    let tools = BaoTools(tools.into_iter().collect());
    change(client, tools_id(), &tools)
}

fn give_token(client: &mut Client, tool: BaoToolId, token: &str) {
    let token = Some(Secret::new(token));
    let change = SecretChange::BaoTool { tool, token };
    client.ask(Command::SetSecret(change)).unwrap();
}

fn start_chat(client: &mut Client) -> ChatId {
    let start = StartChat {
        folder: ChatFolder::Throwaway,
        ..start_in(Path::new("/"))
    };
    let chat = start.chat;
    let started = || client.ask(Command::StartChat(start.clone()));
    wait_until(started, Result::is_ok).unwrap();
    chat
}

/// What the chat says in this turn.
fn does(client: &mut Client, chat: ChatId, work: &str, turn: usize) -> String {
    let before = match turn {
        1 => 0,
        turn => finished_turns(client, chat, turn - 1).spoken().len(),
    };
    prompt(client, chat, work);
    finished_turns(client, chat, turn)
        .spoken()
        .split_off(before)
}

fn actions(client: &mut Client, limit: u32) -> Vec<RecordedAction> {
    let filter = ActionFilter {
        group: GroupFilter::Any,
        worker: None,
        chat: None,
        tool: None,
        limit,
        pages: CallPages::Network(None),
        with_bao: true,
    };
    let asked = Command::Git(git::Request::ListActions(filter));
    match client.ask(asked).unwrap() {
        Reply::Git(git::Reply::Actions { bao_actions, .. }) => bao_actions,
        reply => panic!("expected actions, got {reply:?}"),
    }
}

fn statuses(client: &mut Client) -> Vec<ToolStatus> {
    match client.ask(Command::Bao(bao::Request::ListTools)).unwrap() {
        Reply::Bao(bao::Reply::Tools(tools)) => tools,
        reply => panic!("expected tools, got {reply:?}"),
    }
}

#[test]
fn a_sandboxed_chat_uses_bao_with_the_tokens_that_another_machine_has() {
    let runtime = Runtime::new().unwrap();
    let openbao = runtime.block_on(OpenBao::start());
    let harvest = Known::may(
        "harvest",
        &[
            ("secret/data/harvest", &["read", "update", "create"]),
            ("secret/delete/", &["update"]),
        ],
    );
    openbao.know(BAO_TOKEN, harvest);
    openbao.know(SIGNING, Known::may("signing", &[("transit/", &["update"])]));
    let at_atlas = with_openbao(&openbao);
    let at_orion = Folders::with_proxy().with_sandbox();
    at_orion.install("acp_mock", &works_with_bao());
    at_orion.copy("bao");
    let own_login = at_orion.home().join(".vault-token");
    fs::write(&own_login, "made-up-login-of-a-person").unwrap();
    fs::set_permissions(&own_login, Permissions::from_mode(0o000)).unwrap();
    let [atlas, orion] = [&at_atlas, &at_orion].map(Server::start);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    create_network(&mut on_atlas, "atlas");
    join(&mut on_atlas, &mut on_orion, "orion", Role::Worker);
    let mut policy = isolated();
    let programs = at_orion.home().join("bin").to_string_lossy().into_owned();
    policy.limits.extra_folders.value = BTreeMap::from([(programs, FolderUse::Read)]);
    limit_throwaway_chats(&mut on_atlas, &policy);
    let [first, second] = [BaoToolId::generate(), BaoToolId::generate()];
    let reads = tool("Harvest", rules(Rule::Allow, Rule::Ask, Rule::Deny));
    let signs = tool("Signing", rules(Rule::Deny, Rule::Allow, Rule::Deny));
    save_tools(&mut on_atlas, [(first, reads), (second, signs)]).unwrap();
    give_token(&mut on_atlas, first, BAO_TOKEN);
    give_token(&mut on_atlas, second, SIGNING);
    wait_until(
        || settings(&mut on_orion),
        |told| told.iter().any(|(id, _)| *id == tools_id()),
    );

    let chat = start_chat(&mut on_orion);
    let client = &mut on_orion;
    let read = does(client, chat, "bao kv get -field=colour secret/harvest", 1);
    assert_eq!(read, format!("{COLOUR};"));
    prompt(client, chat, "bao kv put -field=version secret/harvest a=b");
    let question = answer_next(client, chat, "allow_once");
    let title = "may this chat write to secret/data/harvest at Harvest?";
    assert!(question.contains(title), "{question}");
    finished_turns(client, chat, 2);
    let signed = does(
        client,
        chat,
        "bao write -field=data transit/sign/k input=aGk=",
        3,
    );
    assert!(signed.contains(COLOUR), "{signed}");
    let deleted = does(client, chat, "bao kv delete -versions=1 secret/harvest", 4);
    assert!(deleted.contains("may not delete at Harvest"), "{deleted}");
    let login = does(
        client,
        chat,
        "bao login -method=userpass username=sam password=a",
        5,
    );
    assert!(login.contains("does not pass on logins"), "{login}");
    let other = does(
        client,
        chat,
        &format!("bao kv get -address={OTHER} secret/a"),
        6,
    );
    assert!(
        other.contains("Not an OpenBao server of Runtime"),
        "{other}"
    );
    let who = does(client, chat, "bao token lookup -format=json", 7);
    assert!(who.contains("policies"), "{who}");
    let environment = does(client, chat, "/usr/bin/env; /bin/cat $BAO_CACERT", 8);
    let address = format!("BAO_ADDR={BAO}");
    for set in [&address, "BAO_CLIENT_TIMEOUT=24h", "VAULT_MAX_RETRIES=0"] {
        assert!(environment.contains(set), "{set}: {environment}");
    }

    for prefix in ["BAO", "VAULT"] {
        let set = format!("{prefix}_TOKEN={PLACEHOLDER}");
        assert!(environment.contains(&set), "{set}: {environment}");
    }

    let spoken = finished_turns(client, chat, 8).spoken();
    for token in [BAO_TOKEN, SIGNING] {
        assert!(!spoken.contains(token), "{spoken}");
    }

    let calls = openbao.calls.lock().unwrap().clone();
    let written: Vec<_> = calls
        .iter()
        .filter(|call| call.method == "PUT" && !call.address.contains("/sys/"))
        .map(|call| (call.address.as_str(), call.token()))
        .collect();
    let expected = [
        ("/v1/secret/data/harvest", Some(BAO_TOKEN)),
        ("/v1/transit/sign/k", Some(SIGNING)),
    ];
    assert_eq!(written, expected);
    assert!(calls.iter().all(|call| !call.address.contains("login")));
    for call in &calls {
        let token = call.token().unwrap();
        assert!([BAO_TOKEN, SIGNING].contains(&token), "{call:?}");
        assert!(!format!("{call:?}").contains(PLACEHOLDER), "{call:?}");
    }

    let done = actions(&mut on_atlas, 100);
    let done: Vec<_> = done
        .iter()
        .map(|it| {
            (
                it.action,
                it.path.as_str(),
                it.tool_name.as_str(),
                it.asked,
                it.outcome,
            )
        })
        .collect();
    let expected = [
        (
            Action::Delete,
            "secret/delete/harvest",
            "Harvest",
            false,
            Outcome::Denied,
        ),
        (
            Action::Write,
            "transit/sign/k",
            "Signing",
            false,
            Outcome::Succeeded,
        ),
        (
            Action::Write,
            "secret/data/harvest",
            "Harvest",
            true,
            Outcome::Succeeded,
        ),
        (
            Action::Read,
            "secret/data/harvest",
            "Harvest",
            false,
            Outcome::Succeeded,
        ),
    ];
    assert_eq!(done, expected);
    assert_eq!(actions(&mut on_atlas, 2).len(), 2);
}

#[test]
fn nothing_is_sent_that_a_person_or_the_group_refuses() {
    let runtime = Runtime::new().unwrap();
    let openbao = runtime.block_on(OpenBao::start());
    let folders = with_openbao(&openbao);
    folders.install("acp_mock", &works_with_bao());
    folders.link("bao");
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    free_throwaway_chats(&mut client);
    let id = BaoToolId::generate();
    let asks = tool("Harvest", rules(Rule::Ask, Rule::Deny, Rule::Deny));
    save_tools(&mut client, [(id, asks.clone())]).unwrap();
    give_token(&mut client, id, BAO_TOKEN);

    let chat = start_chat(&mut client);
    prompt(&mut client, chat, "bao read secret/data/harvest");
    let question = answer_next(&mut client, chat, "reject");
    assert!(question.contains("may this chat read secret/data/harvest at Harvest?"));
    let refused = finished_turns(&mut client, chat, 1).spoken();
    assert!(refused.contains("A person did not allow this"), "{refused}");
    let written = does(&mut client, chat, "bao write secret/data/harvest a=b", 2);
    assert!(
        written.contains("may not write or sign at Harvest"),
        "{written}"
    );
    let own = BaoTool {
        no_group_rules: BaoRules::DENY,
        ..asks
    };
    save_tools(&mut client, [(id, own)]).unwrap();
    let address = does(&mut client, chat, "echo [$BAO_ADDR]", 3);
    assert_eq!(address, "[];");

    assert_eq!(openbao.lines(), Vec::<String>::new());
    let done = actions(&mut client, 100);
    let done: Vec<_> = done.iter().map(|it| (it.action, it.outcome)).collect();
    let expected = [
        (Action::Write, Outcome::Denied),
        (Action::Read, Outcome::Rejected),
    ];
    assert_eq!(done, expected);
}

#[test]
fn a_chat_says_that_bao_is_not_installed() {
    let runtime = Runtime::new().unwrap();
    let openbao = runtime.block_on(OpenBao::start());
    let folders = with_openbao(&openbao);
    folders.install("acp_mock", &works_with_bao());
    let server = Server::start(&folders);
    let mut client = server.connect();
    create_network(&mut client, "atlas");
    free_throwaway_chats(&mut client);
    let notices = |client: &mut Client, chat| {
        let events = finished_turns(client, chat, 1).events();
        let notices = events.into_iter().filter_map(|event| match event {
            Event::NotEnforced(missing) => Some(missing.detail),
            _ => None,
        });
        notices.collect::<Vec<_>>().join(" ")
    };
    let without = start_chat(&mut client);
    prompt(&mut client, without, "echo hello");
    assert!(!notices(&mut client, without).contains("bao"));

    let all = tool("Harvest", BaoRules::same(Rule::Allow));
    save_tools(&mut client, [(BaoToolId::generate(), all)]).unwrap();
    let with = start_chat(&mut client);
    prompt(&mut client, with, "echo hello");
    let notices = notices(&mut client, with);
    assert!(
        notices.contains("the program bao is not installed"),
        "{notices}"
    );
}

#[test]
fn a_tool_shows_how_its_token_is_doing() {
    let runtime = Runtime::new().unwrap();
    let openbao = runtime.block_on(OpenBao::start());
    let folders = with_openbao(&openbao);
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let check = |client: &mut Client, token: &str| {
        let token = Secret::new(token);
        let address = BAO.to_owned();
        client.ask(Command::Bao(bao::Request::CheckToken { address, token }))
    };
    match check(&mut client, BAO_TOKEN).unwrap() {
        Reply::Bao(bao::Reply::Checked(checked)) => {
            assert_eq!(checked.policies, ["default", "harvest"]);
            assert_eq!(checked.expires_at, None);
        }
        reply => panic!("expected a token, got {reply:?}"),
    }

    let refused = check(&mut client, "s.unknown").unwrap_err();
    assert_eq!(refused.reason, ErrorReason::SignInNeeded);

    let id = BaoToolId::generate();
    let all = tool("Harvest", BaoRules::same(Rule::Allow));
    save_tools(&mut client, [(id, all.clone())]).unwrap();
    assert_eq!(statuses(&mut client)[0].state, ToolState::NoToken);
    give_token(&mut client, id, BAO_TOKEN);
    let known = wait_until(
        || statuses(&mut client).remove(0),
        |it| it.state == ToolState::SignedIn,
    );
    assert_eq!(known.policies, ["default", "harvest"]);

    let moved = BaoTool {
        address: OTHER.to_owned(),
        ..all
    };
    let refused = save_tools(&mut client, [(id, moved)]).unwrap_err();
    assert!(refused.message.contains("keeps the address"), "{refused:?}");
    save_tools(&mut client, []).unwrap();
    save_tools(&mut client, [(id, tool("Harvest", BaoRules::DENY))]).unwrap();
    assert_eq!(statuses(&mut client)[0].state, ToolState::NoToken);
}

#[test]
fn no_two_tools_have_one_name() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut client = server.connect();
    create_network(&mut client, "atlas");
    let git = GitToolId::generate();
    let of_git = git::GitTool {
        no_group_rules: GitRules::DENY,
        ..git_tool(ADDRESS)
    };
    save(&mut client, [(git, of_git)]).unwrap();
    set_token(&mut client, git, TOKEN).unwrap();
    name_tool(&mut client, git, "Willow").unwrap();
    let bao = BaoToolId::generate();
    let taken = save_tools(&mut client, [(bao, tool("willow", BaoRules::DENY))]).unwrap_err();
    assert!(taken.message.contains("already a tool called"), "{taken:?}");
    save_tools(&mut client, [(bao, tool("Harvest", BaoRules::DENY))]).unwrap();
    let taken = name_tool(&mut client, git, "HARVEST").unwrap_err();
    assert!(taken.message.contains("already a tool called"), "{taken:?}");
    let twice = [BaoToolId::generate(), bao].map(|id| (id, tool("Harvest", BaoRules::DENY)));
    assert!(save_tools(&mut client, twice).is_err());
    let names = GitToolNames::default();
    change(&mut client, server::git::names_id(), &names).unwrap();
    save_tools(&mut client, [(bao, tool("Willow", BaoRules::DENY))]).unwrap();
}

#[test]
fn the_rules_of_a_deleted_group_go() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut client = server.connect();
    create_network(&mut client, "atlas");
    let group = GroupId::generate();
    let setting = SettingId::Group(Some(group));
    let studio = Group {
        name: "Studio".to_owned(),
        ..no_group(&mut client)
    };
    change(&mut client, setting.clone(), &studio).unwrap();
    let id = BaoToolId::generate();
    let mut of_group = tool("Harvest", BaoRules::DENY);
    of_group.rules.insert(group, BaoRules::same(Rule::Ask));
    save_tools(&mut client, [(id, of_group)]).unwrap();
    let deleted = vec![(setting, None)];
    client
        .ask(Command::ChangeSettings {
            changes: deleted,
            based_on: Vec::new(),
        })
        .unwrap();
    let told = settings(&mut client);
    let tools = told.iter().find(|(id, _)| *id == tools_id()).unwrap();
    let tools: BaoTools = tools.1.read().unwrap();
    assert!(tools.0[&id].rules.is_empty());
}

const ROOT: &str = "made-up-root";

/// The OpenBao that `mise.toml` names, with nothing in it but what a test puts there.
struct RealOpenBao {
    process: Child,
    folder: tempfile::TempDir,
    address: String,
}

impl Drop for RealOpenBao {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

impl RealOpenBao {
    fn start() -> Self {
        let folder = tempfile::tempdir().unwrap();
        let free = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = free.local_addr().unwrap().port();
        drop(free);
        let process = Program::new("bao")
            .args(["server", "-dev-tls", "-dev-no-store-token"])
            .arg(format!("-dev-tls-cert-dir={}", folder.path().display()))
            .arg(format!("-dev-root-token-id={ROOT}"))
            .arg(format!("-dev-listen-address=127.0.0.1:{port}"))
            .env("HOME", folder.path())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let openbao = Self {
            process,
            folder,
            address: format!("https://127.0.0.1:{port}"),
        };
        wait_until(
            || openbao.command(&["token", "lookup"]).status().unwrap(),
            std::process::ExitStatus::success,
        );

        openbao
    }

    fn authority(&self) -> PathBuf {
        self.folder.path().join("vault-ca.pem")
    }

    fn command(&self, arguments: &[&str]) -> Program {
        let mut command = Program::new("bao");
        command
            .args(arguments)
            .env_remove("VAULT_TOKEN")
            .env("HOME", self.folder.path())
            .env("BAO_ADDR", &self.address)
            .env("BAO_CACERT", self.authority())
            .env("BAO_TOKEN", ROOT)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }

    fn run(&self, arguments: &[&str]) -> String {
        let output = self.command(arguments).output().unwrap();
        assert!(output.status.success(), "{arguments:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap()
    }
}

#[test]
fn a_chat_works_with_a_real_openbao() {
    let openbao = RealOpenBao::start();
    openbao.run(&["secrets", "enable", "transit"]);
    openbao.run(&["write", "-f", "transit/keys/harbour", "type=ed25519"]);
    openbao.run(&["kv", "put", "secret/harvest", &format!("colour={COLOUR}")]);
    let policy = openbao.folder.path().join("harvest.hcl");
    let rules_of_token = r#"
        path "secret/data/harvest" { capabilities = ["create", "read", "update", "delete"] }
        path "secret/delete/*" { capabilities = ["update"] }
        path "secret/metadata/*" { capabilities = ["list"] }"#;
    fs::write(&policy, rules_of_token).unwrap();
    openbao.run(&["policy", "write", "harvest", policy.to_str().unwrap()]);
    let signing = openbao.folder.path().join("signing.hcl");
    fs::write(
        &signing,
        r#"path "transit/sign/*" { capabilities = ["update"] }"#,
    )
    .unwrap();
    openbao.run(&["policy", "write", "signing", signing.to_str().unwrap()]);
    for (token, policy) in [(BAO_TOKEN, "harvest"), (SIGNING, "signing")] {
        let id = format!("-id={token}");
        let policy = format!("-policy={policy}");
        openbao.run(&["token", "create", &id, &policy, "-period=1h"]);
    }

    let folders = with_proxy_that("", &openbao.authority());
    folders.install("acp_mock", &works_with_bao());
    folders.link("bao");
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    let client = &mut client;
    create_network(client, "atlas");
    free_throwaway_chats(client);
    let [first, second] = [BaoToolId::generate(), BaoToolId::generate()];
    let at_address = |name: &str| BaoTool {
        address: openbao.address.clone(),
        ..tool(name, rules(Rule::Allow, Rule::Allow, Rule::Deny))
    };
    save_tools(
        client,
        [
            (first, at_address("Harvest")),
            (second, at_address("Signing")),
        ],
    )
    .unwrap();
    give_token(client, first, BAO_TOKEN);
    give_token(client, second, SIGNING);
    let known = wait_until(
        || statuses(client),
        |all| all.iter().all(|it| it.state == ToolState::SignedIn),
    );
    assert!(known.iter().all(|it| it.expires_at.is_none()));
    let policies = &known.iter().find(|it| it.tool == first).unwrap().policies;
    assert_eq!(*policies, ["default", "harvest"]);

    let chat = start_chat(client);
    let expected = [
        ("bao kv get -field=colour secret/harvest", COLOUR),
        ("bao kv put -field=version secret/harvest colour=red", "2"),
        ("bao kv get -field=colour secret/harvest", "red"),
        ("bao kv list secret/", "harvest"),
        ("bao list secret/metadata", "harvest"),
        (
            "bao write -field=signature transit/sign/harbour input=aGk=",
            "vault:v1:",
        ),
        ("bao kv delete secret/harvest", "may not delete at Harvest"),
        (
            "bao kv delete -versions=1 secret/harvest",
            "may not delete at Harvest",
        ),
        (
            "bao read secret/data/other",
            "No token that this chat may use reaches",
        ),
        ("bao token create", "does not pass on requests for tokens"),
        (
            "bao kv get -wrap-ttl=60 secret/harvest",
            "with the header x-vault-wrap-ttl",
        ),
        (
            "bao kv get -namespace=team secret/harvest",
            "with the header x-vault-namespace",
        ),
        ("bao token lookup", "harvest"),
    ];
    for (index, (work, said)) in expected.into_iter().enumerate() {
        let done = does(client, chat, work, index + 1);

        assert!(done.contains(said), "{work}: {done}");
    }

    let spoken = finished_turns(client, chat, expected.len()).spoken();
    for token in [BAO_TOKEN, SIGNING, ROOT] {
        assert!(!spoken.contains(token), "{spoken}");
    }
}
