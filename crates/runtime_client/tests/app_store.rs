#![allow(clippy::unwrap_used)]

use runtime_client::app::{
    RequestError, Runtime,
    testing::{PretendRuntime, group, pretend},
};
use runtime_protocol::{
    app::{self, Address, Change, Event, Expects, Record, Scope},
    command::{Command, ErrorReason, FromServer, Reply},
    id::{AppId, GroupId, MachineId},
    raw::RawJson,
    settings::Role,
};
use tokio::sync::mpsc::UnboundedReceiver;

type Messages = UnboundedReceiver<FromServer>;

struct Network {
    runtime: PretendRuntime,
    app: AppId,
    atlas: MachineId,
    willow: MachineId,
}

/// `atlas` is a control plane node and `willow` a worker.
fn network() -> Network {
    let runtime = pretend();
    Network {
        app: AppId::new("swarm"),
        atlas: runtime.add_machine("atlas", Role::ControlPlane),
        willow: runtime.add_machine("willow", Role::Worker),
        runtime,
    }
}

impl Network {
    fn start(&self, machine: &MachineId) -> (Runtime, Messages) {
        let (server, mut messages) = self.runtime.start_server(&self.app, machine);
        let first = next(&mut messages);
        assert!(matches!(first, Some(Event::Started(_))), "{first:?}");
        (server, messages)
    }

    fn add_group(&self, machines: &[&MachineId]) -> Scope {
        let id = GroupId::generate();
        let added = group("Work", machines.iter().copied());
        self.runtime.set_group(Some(id), added);
        Scope::Group(Some(id))
    }
}

fn next(messages: &mut Messages) -> Option<Event> {
    match messages.try_recv().ok()? {
        FromServer::App(event) => Some(event),
        other => panic!("{other:?} is not about an app"),
    }
}

fn at(scope: Scope, key: &str) -> Address {
    Address {
        scope,
        key: key.to_owned(),
    }
}

fn json(text: &str) -> RawJson {
    RawJson::parse(text.to_owned()).unwrap()
}

fn put(address: Address, value: &str) -> Change {
    Change {
        address,
        value: Some(json(value)),
        expects: Expects::Anything,
    }
}

fn delete(address: Address) -> Change {
    Change {
        address,
        value: None,
        expects: Expects::Anything,
    }
}

fn reason<T: std::fmt::Debug>(result: Result<T, RequestError>) -> ErrorReason {
    match result.unwrap_err() {
        RequestError::Refused(error) => error.reason,
        RequestError::Disconnected => panic!("the connection was lost"),
    }
}

async fn follow(server: &Runtime, scope: Option<Scope>, prefix: &str) {
    let command = app::Command::Follow {
        scope,
        prefix: prefix.to_owned(),
    };
    let reply = server.request(Command::App(command)).await.unwrap();
    assert_eq!(reply, Reply::Done);
}

fn keys(records: &[Record]) -> Vec<&str> {
    let keys = records.iter().map(|record| record.address.key.as_str());
    keys.collect()
}

#[tokio::test]
async fn a_record_is_read_on_every_machine_as_it_was_written() {
    let network = network();
    let (atlas, _messages) = network.start(&network.atlas);
    let (willow, _messages) = network.start(&network.willow);
    let address = at(Scope::Network, "names/captain");

    let version = atlas
        .write(vec![put(address.clone(), r#"{ "a": 1.0 }"#)])
        .await
        .unwrap();

    let record = willow.read(address).await.unwrap().unwrap();
    assert_eq!(record.value.as_str(), r#"{ "a": 1.0 }"#);
    assert_eq!(record.version, version);
}

#[tokio::test]
async fn an_app_does_not_see_the_records_of_another() {
    let network = network();
    let (swarm, _messages) = network.start(&network.atlas);
    let memories = AppId::new("memories");
    let (memories, _messages) = network.runtime.start_server(&memories, &network.atlas);
    let address = at(Scope::Network, "name");

    swarm.write(vec![put(address.clone(), "1")]).await.unwrap();

    assert_eq!(memories.read(address).await.unwrap(), None);
}

#[tokio::test]
async fn only_one_of_two_machines_claims_a_run() {
    let network = network();
    let (atlas, _messages) = network.start(&network.atlas);
    let (willow, _messages) = network.start(&network.willow);
    let claim = |machine: &str| Change {
        expects: Expects::Nothing,
        ..put(at(Scope::Network, "runs/nightly/1"), machine)
    };

    let first = atlas.write(vec![claim("1")]).await.unwrap();
    assert_eq!(
        reason(willow.write(vec![claim("2")]).await),
        ErrorReason::Changed
    );

    let take_over = |version| Change {
        expects: Expects::Version(version),
        ..claim("2")
    };
    assert_eq!(
        reason(willow.write(vec![take_over(first + 1)]).await),
        ErrorReason::Changed
    );
    assert!(willow.write(vec![take_over(first)]).await.is_ok());
}

#[tokio::test]
async fn a_write_makes_all_of_its_changes_or_none() {
    let network = network();
    let (server, _messages) = network.start(&network.atlas);
    let missing = Change {
        expects: Expects::Version(7),
        ..put(at(Scope::Network, "b"), "2")
    };

    let refused = server
        .write(vec![put(at(Scope::Network, "a"), "1"), missing])
        .await;

    assert_eq!(reason(refused), ErrorReason::Changed);
    assert_eq!(server.list(None, "").await.unwrap(), []);
}

#[tokio::test]
async fn a_version_is_not_used_again_after_a_deletion() {
    let network = network();
    let (server, _messages) = network.start(&network.atlas);
    let address = at(Scope::Network, "a");

    let first = server.write(vec![put(address.clone(), "1")]).await.unwrap();
    let deleted = server.write(vec![delete(address.clone())]).await.unwrap();
    let second = server.write(vec![put(address, "1")]).await.unwrap();

    assert!(first < deleted && deleted < second);
}

#[tokio::test]
async fn a_list_is_ordered_and_has_every_page() {
    let network = network();
    let (server, _messages) = network.start(&network.atlas);
    for start in (0..1100).step_by(100) {
        let changes = (start..start + 100)
            .rev()
            .map(|number| put(at(Scope::Network, &format!("run/{number:04}")), "1"));
        server.write(changes.collect()).await.unwrap();
    }

    server
        .write(vec![put(at(Scope::Network, "other"), "1")])
        .await
        .unwrap();

    let listed = server.list(Some(Scope::Network), "run/").await.unwrap();
    let expected: Vec<_> = (0..1100).map(|number| format!("run/{number:04}")).collect();
    assert_eq!(keys(&listed), expected);
}

#[tokio::test]
async fn a_page_of_large_records_ends_early_and_the_list_goes_on() {
    let network = network();
    let (server, _messages) = network.start(&network.atlas);
    let value = format!("\"{}\"", "v".repeat(60_000));
    for start in (0..80).step_by(4) {
        let changes = (start..start + 4)
            .map(|number| put(at(Scope::Network, &format!("{number:02}")), &value));
        server.write(changes.collect()).await.unwrap();
    }

    let page = app::Command::List {
        scope: None,
        prefix: String::new(),
        after: None,
        limit: 500,
    };
    let reply = server.request(Command::App(page)).await.unwrap();
    let Reply::App(app::Reply::Records { records, has_more }) = reply else {
        panic!("{reply:?} is not a list");
    };
    assert!(has_more && records.len() < 80);
    assert_eq!(server.list(None, "").await.unwrap().len(), 80);
}

#[tokio::test]
async fn the_records_of_a_group_are_only_for_its_machines() {
    let network = network();
    let scope = network.add_group(&[&network.atlas]);
    let (atlas, _messages) = network.start(&network.atlas);
    let (willow, _messages) = network.start(&network.willow);
    atlas
        .write(vec![
            put(at(scope, "a"), "1"),
            put(at(Scope::Network, "a"), "2"),
        ])
        .await
        .unwrap();

    assert_eq!(atlas.list(None, "").await.unwrap().len(), 2);
    let seen = willow.list(None, "").await.unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].address, at(Scope::Network, "a"));
    assert_eq!(
        reason(willow.read(at(scope, "a")).await),
        ErrorReason::NotAllowed
    );
    assert_eq!(
        reason(willow.write(vec![put(at(scope, "a"), "3")]).await),
        ErrorReason::NotAllowed
    );
    let unknown = Scope::Group(Some(GroupId::generate()));
    assert_eq!(
        reason(atlas.list(Some(unknown), "").await),
        ErrorReason::InvalidRequest
    );
}

#[tokio::test]
async fn following_tells_what_is_there_and_then_each_change() {
    let network = network();
    let (atlas, _messages) = network.start(&network.atlas);
    let (willow, mut messages) = network.start(&network.willow);
    let address = at(Scope::Network, "duty/a");
    atlas.write(vec![put(address.clone(), "1")]).await.unwrap();

    follow(&willow, Some(Scope::Network), "duty/").await;
    let Some(Event::Record(record)) = next(&mut messages) else {
        panic!("the record was not sent");
    };
    assert_eq!(record.value, json("1"));

    atlas
        .write(vec![
            put(address.clone(), "2"),
            put(at(Scope::Network, "other"), "1"),
        ])
        .await
        .unwrap();
    let Some(Event::Record(record)) = next(&mut messages) else {
        panic!("the change was not sent");
    };
    assert_eq!(record.value, json("2"));

    let version = atlas.write(vec![delete(address.clone())]).await.unwrap();
    assert_eq!(
        next(&mut messages),
        Some(Event::RecordGone { address, version })
    );
    assert_eq!(next(&mut messages), None);
}

#[tokio::test]
async fn nothing_more_arrives_after_unfollowing() {
    let network = network();
    let (server, mut messages) = network.start(&network.atlas);
    follow(&server, None, "").await;
    let command = app::Command::Unfollow {
        scope: None,
        prefix: String::new(),
    };
    server.request(Command::App(command)).await.unwrap();

    server
        .write(vec![put(at(Scope::Network, "a"), "1")])
        .await
        .unwrap();

    assert_eq!(next(&mut messages), None);
}

#[tokio::test]
async fn a_machine_that_leaves_a_group_is_told_that_its_records_are_gone() {
    let network = network();
    let scope = network.add_group(&[&network.atlas, &network.willow]);
    let Scope::Group(id) = scope else {
        unreachable!()
    };
    let (willow, mut messages) = network.start(&network.willow);
    follow(&willow, None, "").await;
    let address = at(scope, "a");
    let version = willow.write(vec![put(address.clone(), "1")]).await.unwrap();
    assert!(matches!(next(&mut messages), Some(Event::Record(_))));

    let without_it = group("Work", [&network.atlas]);
    network.runtime.set_group(id, without_it);
    let gone = Event::RecordGone { address, version };
    assert_eq!(next(&mut messages), Some(gone));

    let with_it = group("Work", [&network.atlas, &network.willow]);
    network.runtime.set_group(id, with_it);
    assert!(matches!(next(&mut messages), Some(Event::Record(_))));
}

#[tokio::test]
async fn removing_a_group_removes_its_records() {
    let network = network();
    let scope = network.add_group(&[&network.atlas]);
    let Scope::Group(Some(id)) = scope else {
        unreachable!()
    };
    let (server, mut messages) = network.start(&network.atlas);
    follow(&server, None, "").await;
    let address = at(scope, "a");
    let written = server.write(vec![put(address.clone(), "1")]).await.unwrap();
    next(&mut messages);

    network.runtime.remove_group(id);

    let Some(Event::RecordGone { version, .. }) = next(&mut messages) else {
        panic!("the server was not told");
    };
    assert!(version > written);
    let again = group("Work", [&network.atlas]);
    network.runtime.set_group(Some(id), again);
    assert_eq!(server.read(address).await.unwrap(), None);
}

#[tokio::test]
async fn while_cut_off_a_worker_reads_what_it_followed_and_nobody_writes() {
    let network = network();
    let (atlas, mut atlas_messages) = network.start(&network.atlas);
    let (willow, mut messages) = network.start(&network.willow);
    let duty = at(Scope::Network, "duty/a");
    let name = at(Scope::Network, "name/a");
    let both = vec![put(duty.clone(), "1"), put(name.clone(), "1")];
    atlas.write(both).await.unwrap();
    follow(&willow, None, "duty/").await;
    next(&mut messages);

    network.runtime.cut_off(&network.willow);

    assert_eq!(next(&mut messages), Some(Event::StoreInReach(false)));
    assert!(willow.read(duty.clone()).await.unwrap().is_some());
    assert_eq!(willow.list(None, "duty/").await.unwrap().len(), 1);
    assert_eq!(
        reason(willow.read(name.clone()).await),
        ErrorReason::Unavailable
    );
    assert_eq!(
        reason(willow.write(vec![put(duty.clone(), "2")]).await),
        ErrorReason::Unavailable
    );

    atlas.write(vec![put(duty.clone(), "3")]).await.unwrap();
    assert_eq!(next(&mut messages), None);
    network.runtime.reconnect(&network.willow);
    assert_eq!(next(&mut messages), Some(Event::StoreInReach(true)));
    let Some(Event::Record(record)) = next(&mut messages) else {
        panic!("the change was not sent");
    };
    assert_eq!(record.value, json("3"));

    network.runtime.cut_off(&network.atlas);
    assert_eq!(next(&mut atlas_messages), Some(Event::StoreInReach(false)));
    willow.write(vec![put(name.clone(), "4")]).await.unwrap();
    let copy = atlas.read(name).await.unwrap().unwrap();
    assert_eq!(copy.value, json("1"));
}

#[tokio::test]
async fn an_unsure_write_is_made_and_the_next_one_is_answered() {
    let network = network();
    let (atlas, _messages) = network.start(&network.atlas);
    let (willow, _messages) = network.start(&network.willow);
    let duty = at(Scope::Network, "duty/a");
    network.runtime.leave_next_write_unsure(&network.willow);

    atlas.write(vec![put(duty.clone(), "1")]).await.unwrap();
    let too_late = Change {
        expects: Expects::Nothing,
        ..put(duty.clone(), "2")
    };
    let refused = willow.write(vec![too_late]).await;
    assert_eq!(reason(refused), ErrorReason::Changed);
    let unsure = willow.write(vec![put(duty.clone(), "3")]).await;
    assert_eq!(reason(unsure), ErrorReason::Unsure);

    let saved = atlas.read(duty.clone()).await.unwrap().unwrap();
    assert_eq!(saved.value, json("3"));
    willow.write(vec![put(duty, "4")]).await.unwrap();
}

#[tokio::test]
async fn a_server_that_starts_again_while_cut_off_reads_what_the_one_before_followed() {
    let network = network();
    let (willow, _messages) = network.start(&network.willow);
    let duty = at(Scope::Network, "duty/a");
    willow.write(vec![put(duty.clone(), "1")]).await.unwrap();
    follow(&willow, None, "duty/").await;
    network.runtime.cut_off(&network.willow);

    let (willow, mut messages) = network.start(&network.willow);

    assert_eq!(next(&mut messages), Some(Event::StoreInReach(false)));
    assert!(willow.read(duty).await.unwrap().is_some());
}

#[tokio::test]
async fn there_is_no_store_outside_a_network() {
    let network = network();
    let (server, mut messages) = network.start(&network.atlas);

    network.runtime.set_in_network(&network.atlas, false);

    let Some(Event::Started(started)) = next(&mut messages) else {
        panic!("the server was not told");
    };
    assert_eq!(started.network, None);
    assert_eq!(
        reason(server.list(None, "").await),
        ErrorReason::Unavailable
    );
}

#[tokio::test]
async fn a_malformed_write_is_refused() {
    let network = network();
    let (server, _messages) = network.start(&network.atlas);
    let here = |key: &str| put(at(Scope::Network, key), "1");

    for changes in [
        vec![],
        vec![here("")],
        vec![here("a\nb")],
        vec![here(&"k".repeat(201))],
        vec![here("a"), here("a")],
    ] {
        assert_eq!(
            reason(server.write(changes).await),
            ErrorReason::InvalidRequest
        );
    }

    assert!(server.write(vec![here(&"k".repeat(200))]).await.is_ok());
}

#[tokio::test]
async fn a_write_over_a_limit_is_refused() {
    let network = network();
    let (server, _messages) = network.start(&network.atlas);
    let of_size = |key: usize, size: usize| {
        let value = format!("\"{}\"", "v".repeat(size - 2));
        put(at(Scope::Network, &format!("{key:04}")), &value)
    };
    let largest = 64 * 1024;

    assert!(server.write(vec![of_size(0, largest)]).await.is_ok());
    for changes in [
        vec![of_size(0, largest + 1)],
        (0..4).map(|key| of_size(key, largest)).collect(),
        (0..101).map(|key| of_size(key, 2)).collect(),
    ] {
        assert_eq!(reason(server.write(changes).await), ErrorReason::TooLarge);
    }
}

#[tokio::test]
async fn an_app_has_at_most_20000_records() {
    let network = network();
    let (server, _messages) = network.start(&network.atlas);
    for start in (0..20_000).step_by(100) {
        let changes =
            (start..start + 100).map(|number| put(at(Scope::Network, &number.to_string()), "1"));
        server.write(changes.collect()).await.unwrap();
    }

    let one_more = put(at(Scope::Network, "more"), "1");
    assert_eq!(
        reason(server.write(vec![one_more.clone()]).await),
        ErrorReason::TooLarge
    );
    let instead = vec![delete(at(Scope::Network, "0")), one_more];
    assert!(server.write(instead).await.is_ok());
}
