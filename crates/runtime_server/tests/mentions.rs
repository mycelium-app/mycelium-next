#![allow(clippy::unwrap_used)]

mod server;

use std::{
    collections::BTreeSet,
    fs::{self, File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    process::Command as Program,
};

use runtime_protocol::{
    command::{Command, ErrorReason, Reply, SecretChange, StartChat},
    id::{ChatId, GroupId, McpServerId, Timestamp},
    log::{ChatFolder, Event, Status},
    mcp::{
        AccountState, AccountStatus, FromMcp, McpSecrets, Secret, ServerState, ServerStatus, ToMcp,
    },
    mentions::{Author, Mention, Named, Place},
    settings::{Group, McpServer, McpServerKind, SettingId},
};

use crate::server::{
    Client, Folders, Server,
    network::{WITHIN, change, create_network, mcp_servers, no_group, settings, wait_until},
};

/// In place of `runtime_mcp`: passes on what a test writes into its pipe, and writes down
/// each message.
const STANDS_IN: &str = r#"#!/bin/sh
/bin/cat "$0.pipe" &
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$0.heard"
done
kill $!
"#;

/// A stand-in for `runtime_mcp` with one router that has one account.
struct Router {
    pipe: File,
    heard: PathBuf,
    router: McpServerId,
    account: McpServerId,
}

impl Router {
    fn install(folders: Folders) -> (Folders, Self) {
        folders.install("stands_in", STANDS_IN);
        let program = folders.home().join("bin/stands_in");
        let pipe = program.with_extension("pipe");
        let made = Program::new("mkfifo").arg(&pipe).status().unwrap();
        assert!(made.success());
        let router = Self {
            pipe: OpenOptions::new()
                .read(true)
                .write(true)
                .open(pipe)
                .unwrap(),
            heard: program.with_extension("heard"),
            router: McpServerId::generate(),
            account: McpServerId::generate(),
        };
        (folders.with_mcp_at(program), router)
    }

    fn pass_on(&mut self, message: &FromMcp) {
        let message = serde_json::to_string(message).unwrap();
        writeln!(self.pipe, "{message}").unwrap();
    }

    /// Puts the router among the settings with mentions on, and waits until the network has
    /// its account.
    fn set_up(&mut self, client: &mut Client) {
        self.add(client, self.router);
        wait_until(
            || lines(&self.heard),
            |heard| heard.iter().any(|line| line.contains("for_routers")),
        );
        self.offer(self.router, &[self.account]);
        wait_until(|| mcp_servers(client), |servers| self.is_listed(servers)).unwrap();
    }

    fn add(&self, client: &mut Client, router: McpServerId) {
        let setting = McpServer {
            name: "router".to_owned(),
            kind: McpServerKind::Http {
                allow_private_addresses: true,
                client_id: None,
                mentions: true,
            },
        };
        change(client, SettingId::McpServer(router), &setting).unwrap();
        let secrets = McpSecrets {
            address: Some(Secret::new("http://127.0.0.1:9")),
            ..McpSecrets::default()
        };
        let entered = SecretChange::McpServer {
            server: router,
            secrets: Some(secrets),
        };
        client.ask(Command::SetSecret(entered)).unwrap();
    }

    /// Passes on the list of accounts that a router gives.
    fn offer(&mut self, router: McpServerId, accounts: &[McpServerId]) {
        let status = |account: &McpServerId| ServerStatus {
            server: *account,
            app: None,
            router: None,
            account: Some(AccountStatus {
                router,
                name: "Sam mail".to_owned(),
                service: "Garden Chat".to_owned(),
                icon: Vec::new(),
                state: AccountState::Connected,
                expires_at: None,
            }),
            lost_mentions: None,
            shown_address: None,
            state: ServerState::Ready,
            tools: Vec::new(),
            skipped: Vec::new(),
            offers_instructions: false,
            has_saved_instructions: false,
            is_client_refused: false,
            has_client_secret: false,
            signed_in_for: None,
            person: None,
            old_sign_in_remains: None,
        };
        let accounts = accounts.iter().map(status).collect();
        self.pass_on(&FromMcp::AccountsChanged { router, accounts });
    }

    fn is_listed<E>(&self, servers: &Result<Vec<ServerStatus>, E>) -> bool {
        let servers = servers.as_ref().ok();
        servers.is_some_and(|servers| servers.iter().any(|it| it.server == self.account))
    }

    fn is_gone<E>(&self, servers: &Result<Vec<ServerStatus>, E>) -> bool {
        servers.is_ok() && !self.is_listed(servers)
    }

    /// Sends a mention, and returns once it was accepted `times` times.
    fn send(&mut self, mention: &Mention, times: usize) {
        self.pass_on(&FromMcp::Mentioned {
            router: self.router,
            mention: Box::new(mention.clone()),
        });
        let stored = ToMcp::MentionStored {
            router: self.router,
            mention: mention.id.clone(),
        };
        let stored = serde_json::to_string(&stored).unwrap();
        wait_until(
            || lines(&self.heard),
            |heard| heard.iter().filter(|line| **line == stored).count() == times,
        );
    }

    fn mention(&self, group: GroupId, text: &str) -> Mention {
        let named = |id: &str, name: &str| Named {
            id: id.to_owned(),
            name: name.to_owned(),
        };
        Mention {
            id: format!("{}:{text}", self.account),
            group,
            service: "Garden Chat".to_owned(),
            account: self.account,
            at: Timestamp(1_799_064_000_000),
            message: "1190000000000000301".to_owned(),
            server: Some(named("1190000000000000001", "Garden club")),
            place: Place {
                id: "1190000000000000101".to_owned(),
                name: Some("planting".to_owned()),
                parent: None,
            },
            author: Author {
                id: "1190000000000000201".to_owned(),
                name: "Sam".to_owned(),
                bot: false,
            },
            text: text.to_owned(),
            link: None,
            reply_to: None,
            attachments: Vec::new(),
            context: Vec::new(),
        }
    }
}

fn lines(file: &Path) -> Vec<String> {
    let text = fs::read_to_string(file).unwrap_or_default();
    let whole = text.split_inclusive('\n');
    let whole = whole.filter_map(|line| line.strip_suffix('\n'));
    whole.map(str::to_owned).collect()
}

/// A group without a route, on this machine if `is_here` is set.
fn save_group(client: &mut Client, group: GroupId, is_here: bool) {
    let me = client.machines()[0].machine.clone();
    let setting = Group {
        name: "Work".to_owned(),
        machines: is_here.then_some(me).into_iter().collect(),
        routes: BTreeSet::new(),
        default_route: None,
        ..no_group(client)
    };
    change(client, SettingId::Group(Some(group)), &setting).unwrap();
}

fn chats(client: &mut Client, count: usize) -> Vec<ChatId> {
    wait_until(
        || client.list(Default::default()),
        |chats| chats.len() == count,
    )
}

/// What the chat was prompted with and why it is paused.
fn prompt_and_pause(client: &mut Client, chat: ChatId) -> (String, String) {
    client.wait_for_status(chat, Status::Paused);
    let queued = |event| match event {
        Event::PromptQueued(queued) => Some(queued.content.as_str().to_owned()),
        _ => None,
    };
    let paused = |event| match event {
        Event::ChatPaused(paused) => Some(paused.detail),
        _ => None,
    };
    let transcript = client.follow_until(chat, |it| !it.pick(paused).is_empty());
    client.ask(Command::Unfollow { chat }).unwrap();
    (
        transcript.pick(queued).concat(),
        transcript.pick(paused).concat(),
    )
}

#[test]
fn a_mention_that_is_delivered_twice_starts_one_chat_and_is_accepted_both_times() {
    let (folders, mut router) = Router::install(Folders::new());
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    router.set_up(&mut client);
    let group = GroupId::generate();
    save_group(&mut client, group, true);
    let beans = router.mention(group, "when do the beans go in?");

    router.send(&beans, 1);
    let first = chats(&mut client, 1);
    router.send(&beans, 2);
    router.send(&router.mention(group, "and the peas?"), 1);

    let both = chats(&mut client, 2);
    assert!(both.contains(&first[0]));
}

#[test]
fn a_mention_that_was_accepted_starts_its_chat_after_the_server_was_killed() {
    let (folders, mut router) = Router::install(Folders::new());
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    router.set_up(&mut client);
    let group = GroupId::generate();
    save_group(&mut client, group, false);
    let beans = router.mention(group, "when do the beans go in?");
    router.send(&beans, 1);
    assert_eq!(client.list(Default::default()), []);
    server.kill();

    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    wait_until(
        || mcp_servers(&mut client),
        |servers| router.is_listed(servers),
    )
    .unwrap();
    save_group(&mut client, group, true);
    chats(&mut client, 1);
    router.send(&beans, 2);
    router.send(&router.mention(group, "and the peas?"), 1);

    chats(&mut client, 2);
}

#[test]
fn a_mention_starts_a_chat_in_a_group_without_a_route_where_a_person_cannot() {
    let (folders, mut router) = Router::install(Folders::new());
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    router.set_up(&mut client);
    let group = GroupId::generate();
    save_group(&mut client, group, true);

    router.send(&router.mention(group, "when do the beans go in?"), 1);

    let chat = chats(&mut client, 1)[0];
    let (prompt, reason) = prompt_and_pause(&mut client, chat);
    assert!(prompt.contains("when do the beans go in?"), "{prompt}");
    assert!(!reason.is_empty());
    let by_person = StartChat {
        chat: ChatId::generate(),
        group: Some(group),
        folder: ChatFolder::Throwaway,
        tags: BTreeSet::new(),
        route: None,
        agent: None,
        limits: Default::default(),
        place: Default::default(),
        inputs: Default::default(),
        repository: None,
    };
    let refused = client.ask(Command::StartChat(by_person));
    assert_eq!(refused.unwrap_err().reason, ErrorReason::NotAllowed);
}

#[test]
fn a_client_does_not_read_the_accounts_of_a_router() {
    let (folders, mut router) = Router::install(Folders::new());
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");

    router.set_up(&mut client);

    let read = settings(&mut client);
    assert!(
        !read
            .iter()
            .any(|(id, _)| matches!(id, SettingId::Named(name) if name.starts_with("accounts/")))
    );
    let id = SettingId::Named(format!("accounts/{}", router.router));
    let changes = vec![(id, None)];
    let refused = client.ask(Command::ChangeSettings {
        changes,
        based_on: Vec::new(),
    });
    assert_eq!(refused.unwrap_err().reason, ErrorReason::InvalidRequest);
    let Ok(servers) = mcp_servers(&mut client) else {
        panic!("not the servers");
    };
    assert!(router.is_listed(&Ok::<_, Reply>(servers)));
}

#[test]
fn a_router_that_does_not_answer_after_a_restart_keeps_its_accounts_until_it_gives_a_list() {
    let (folders, mut router) = Router::install(Folders::new());
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    router.set_up(&mut client);
    server.kill();

    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    wait_until(
        || mcp_servers(&mut client),
        |servers| router.is_listed(servers),
    )
    .unwrap();
    router.offer(router.router, &[]);

    wait_until(
        || mcp_servers(&mut client),
        |servers| router.is_gone(servers),
    )
    .unwrap();
}

#[test]
fn a_second_router_does_not_get_an_account_although_it_answers_first_after_a_restart() {
    let (folders, mut router) = Router::install(Folders::new());
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    router.set_up(&mut client);
    router.offer(router.router, &[]);
    wait_until(
        || mcp_servers(&mut client),
        |servers| router.is_gone(servers),
    )
    .unwrap();
    server.kill();

    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    let [second, own] = [McpServerId::generate(), McpServerId::generate()];
    router.add(&mut client, second);
    router.offer(second, &[router.account, own]);

    let servers = wait_until(
        || mcp_servers(&mut client).unwrap_or_default(),
        |servers| servers.iter().any(|it| it.server == own),
    );
    let of_second = servers.iter().filter(|it| {
        let account = it.account.as_ref();
        account.is_some_and(|account| account.router == second)
    });
    let of_second: Vec<_> = of_second.map(|it| it.server).collect();
    assert_eq!(of_second, [own]);
}
