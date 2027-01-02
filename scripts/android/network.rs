//! A network of one machine for the app in an emulator, see `scripts/android/emulator.sh`. It
//! does what is written to `$TRIAL_DIR/orders`, one line each, and answers in
//! `$TRIAL_DIR/said`: `invite`, `confirm <name>`, `say <text>` or `quit`.
#![allow(clippy::unwrap_used, dead_code)]

mod server;

use std::{
    env, fs,
    net::{Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    thread,
    time::Duration,
};

use runtime_protocol::{
    command::Command,
    id::Tag,
    settings::{Relays, Role, SettingId},
};
use server::{
    Folders, Server,
    network::{change, create_network, invite, prompt, start_in_group, start_relay},
};
use tokio::runtime::Runtime;

const AGENT: &str = include_str!("../../../scripts/android/agent.mjs");
const A_PERSON_TAKES: Duration = Duration::from_secs(600);

#[test]
#[ignore = "serves an emulator until it is told to quit"]
fn serves_an_emulator() {
    let place = PathBuf::from(env::var_os("TRIAL_DIR").unwrap());
    let port = env::var("RELAY_PORT").unwrap().parse().unwrap();
    let folders = Folders::new();
    let agent = AGENT
        .replace("@MOCK@", acp_mock::binary().to_str().unwrap())
        .replace("@HOME@", folders.home().to_str().unwrap());
    folders.install("acp_mock", &agent);
    folders.link("node");

    let running = Runtime::new().unwrap();
    let at = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let (_relay, address) = running.block_on(start_relay(at));
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(A_PERSON_TAKES);
    create_network(&mut client, "atlas");
    let relays = Relays {
        addresses: vec![address],
        use_public: false,
    };
    change(&mut client, SettingId::Named("relays".to_owned()), &relays).unwrap();

    let mut said = String::new();
    fs::write(place.join("orders"), "").unwrap();
    fs::write(place.join("said"), &said).unwrap();
    for done in 0.. {
        let order = next_order(&place, done);
        let (verb, rest) = order.split_once(' ').unwrap_or((&order, ""));
        let answer = match verb {
            "invite" => {
                fs::write(place.join("code"), invite(&mut client)).unwrap();
                "the code is written".to_owned()
            }
            "confirm" => {
                let (machine, _) = client.next_machine_joining();
                let confirm = Command::ConfirmMachine {
                    machine,
                    name: rest.to_owned(),
                    role: Role::Viewer,
                };
                format!("{:?}", client.ask(confirm))
            }
            "say" => {
                let chat = start_in_group(&mut client, None);
                let tags = [Tag::new("chat")].into();
                client.ask(Command::SetTags { chat, tags }).unwrap();
                prompt(&mut client, chat, rest);
                chat.to_string()
            }
            "quit" => break,
            _ => "unknown".to_owned(),
        };
        said += &format!("> {order}\n{answer}\n");
        fs::write(place.join("said"), &said).unwrap();
    }
}

fn next_order(place: &Path, done: usize) -> String {
    loop {
        let orders = fs::read_to_string(place.join("orders")).unwrap();
        if let Some(order) = orders.lines().nth(done) {
            return order.to_owned();
        }

        thread::sleep(Duration::from_millis(200));
    }
}
