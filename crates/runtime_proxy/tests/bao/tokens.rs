use runtime_protocol::{bao::Action, id::Timestamp};
use runtime_proxy::messages::{
    Command, Reply,
    bao::{Login, Look, Looked, Operation, Request},
};

use crate::support::{BAO_TOKEN, Known, Machine, OpenBao, login};

const MADE: u64 = 1_798_761_600;

#[tokio::test]
async fn a_token_is_checked_and_renewed() {
    let bao = OpenBao::start().await;
    let machine = Machine::control_plane(&bao).await;
    let known = Known {
        is_renewable: true,
        made_at: MADE,
        ends_at: Some(MADE + 3600),
        lifetime: 3600,
        period: 7200,
        ..Known::may("harvest", &[("", &["root"])])
    };
    bao.know(BAO_TOKEN, known);
    let Reply::BaoToken(state) = machine
        .command(Command::CheckBaoToken(login(BAO_TOKEN)))
        .await
    else {
        panic!("the token works");
    };
    assert_eq!(state.policies, ["default", "harvest"]);
    assert!(state.is_renewable);
    assert_eq!(state.ends_at, Some(Timestamp((MADE + 3600) * 1000 + 500)));
    assert_eq!((state.lifetime, state.renewed_at), (3_600_000, None));

    let renewed = machine.command(Command::RenewBaoToken(login(BAO_TOKEN)));
    let Reply::BaoToken(renewed) = renewed.await else {
        panic!("the token can be renewed");
    };
    assert!(renewed.renewed_at > Some(state.made_at));
    assert!(renewed.ends_at > state.ends_at);
}

#[tokio::test]
async fn a_token_that_is_refused_is_not_in_the_answer() {
    let bao = OpenBao::start().await;
    let machine = Machine::control_plane(&bao).await;
    for token in ["s.unknown", "s.un\u{7}readable"] {
        for command in [Command::CheckBaoToken, Command::RenewBaoToken] {
            let reply = machine.command(command(login(token))).await;

            assert!(!format!("{reply:?}").contains(token), "{reply:?}");
        }
    }

    let refused = machine.command(Command::CheckBaoToken(login("s.unknown")));
    assert_eq!(refused.await, Reply::LoginRefused);
    for address in ["http://bao.example.com", "https://bao.example.com/v1"] {
        let login = Login {
            address: address.to_owned(),
            ..login(BAO_TOKEN)
        };
        let reply = machine.command(Command::CheckBaoToken(login)).await;

        assert!(matches!(reply, Reply::Failed { .. }), "{reply:?}");
    }

    assert!(
        bao.calls
            .lock()
            .unwrap()
            .iter()
            .all(|call| call.token() == Some("s.unknown"))
    );
}

#[tokio::test]
async fn the_policies_and_the_mounts_say_what_a_token_may_do() {
    let bao = OpenBao::start().await;
    let machine = Machine::control_plane(&bao).await;
    let may: &[(&str, &[&str])] = &[
        ("secret/data/", &["read", "create"]),
        ("secret/delete/", &["update"]),
        ("secret/metadata/", &["list"]),
    ];
    bao.know("s.small", Known::may("small", may));
    let look = async |path: &str, operation, action| {
        let look = Look {
            login: login("s.small"),
            path: path.to_owned(),
            request: Request::Use { operation, action },
            is_one_of_several: true,
        };
        match machine.command(Command::LookAtBao(look)).await {
            Reply::Looked(looked) => looked,
            reply => panic!("{reply:?}"),
        }
    };
    let read = |path| look(path, Operation::Read, Some(Action::Read));
    let write = |path, action| look(path, Operation::Write, action);

    assert_eq!(read("secret/data/a").await, Looked::May(Action::Read));
    assert_eq!(read("secret/metadata/a").await, Looked::MayNot);
    assert_eq!(read("transit/keys/a").await, Looked::MayNot);
    let list = look("secret/metadata", Operation::List, Some(Action::List));
    assert_eq!(list.await, Looked::May(Action::List));
    let written = write("secret/data/a", Some(Action::Write)).await;
    assert_eq!(written, Looked::May(Action::Write));
    let deleted = write("secret/delete/a", None).await;
    assert_eq!(deleted, Looked::May(Action::Delete));
    let inside = write("secret/data/delete/a", None).await;
    assert_eq!(inside, Looked::May(Action::Write));
    assert_eq!(write("nowhere/delete/a", None).await, Looked::MayNot);
    let system = look("team/sys/policies", Operation::List, None).await;
    assert_eq!(system, Looked::NeverPassedOn);
    let tokens = look("team/auth/token/create", Operation::Write, None).await;
    assert_eq!(tokens, Looked::NeverPassedOn);
}

#[tokio::test]
async fn what_another_machine_says_of_a_request_is_not_relied_on() {
    let bao = OpenBao::start().await;
    let machine = Machine::control_plane(&bao).await;
    let look = async |path: &str, request| {
        let look = Look {
            login: login(BAO_TOKEN),
            path: path.to_owned(),
            request,
            is_one_of_several: true,
        };
        machine.command(Command::LookAtBao(look)).await
    };
    let writes = Request::Use {
        operation: Operation::Write,
        action: Some(Action::Read),
    };
    for path in ["../auth/token/create", "secret/../sys/seal", "sys/seal"] {
        let looked = look(path, writes).await;
        assert_eq!(looked, Reply::Looked(Looked::NeverPassedOn), "{path}");
    }

    let mount = look("../../../auth/token/accessors", Request::LookUpMount);
    assert_eq!(mount.await, Reply::Looked(Looked::NeverPassedOn));
    assert!(bao.calls.lock().unwrap().is_empty());

    let deleted = look("secret/delete/a", writes).await;
    assert_eq!(deleted, Reply::Looked(Looked::May(Action::Delete)));
}
