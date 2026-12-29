#![allow(clippy::unwrap_used)]

mod common;

use std::time::Duration;

use common::{only, secrets, stream_between};
use runtime_mesh::{JoinCode, JoinError, MemoryNetwork, Mesh};
use tokio::time::{sleep, timeout};

const A_WHILE: Duration = Duration::from_secs(60);

fn two_strangers() -> [Mesh; 2] {
    let network = MemoryNetwork::new();

    secrets::<2>().map(|secret| network.start(secret.machine()))
}

fn typed(code: &JoinCode) -> JoinCode {
    code.to_string().parse().unwrap()
}

#[tokio::test(start_paused = true)]
async fn both_machines_show_the_same_pictures_and_then_connect() {
    let [atlas, willow] = two_strangers();
    let relay = "https://relay.example.com/".parse().unwrap();
    let mut invitation = atlas.invite(vec![relay]);
    let code = typed(invitation.code());

    let at_willow = willow.join(&code, None).await.unwrap();
    let at_atlas = invitation.next().await.unwrap();

    assert_eq!(at_willow.pictures(), at_atlas.pictures());
    assert_eq!(at_willow.machine(), atlas.machine());
    assert_eq!(at_atlas.machine(), willow.machine());
    assert_eq!(code.relays()[0].to_string(), "https://relay.example.com/");

    let (joined, let_in) = tokio::join!(at_willow.confirm(), at_atlas.confirm());
    willow.set_network(only(&[&joined.unwrap()]));
    atlas.set_network(only(&[&let_in.unwrap()]));

    stream_between(&willow, &atlas).await;
}

#[tokio::test(start_paused = true)]
async fn pictures_differ_each_time() {
    let [atlas, willow] = two_strangers();
    let mut invitation = atlas.invite(Vec::new());
    let code = typed(invitation.code());

    let first = willow.join(&code, None).await.unwrap();
    invitation.next().await.unwrap();
    let second = willow.join(&code, None).await.unwrap();

    assert_ne!(first.pictures(), second.pictures());
}

#[tokio::test(start_paused = true)]
async fn the_inviter_sees_what_the_joining_machine_calls_itself() {
    let long = "ü".repeat(200);

    for (given, seen) in [
        (None, None),
        (Some(" \n"), None),
        (Some("\0 \u{202e}\u{200b} "), None),
        (Some("willow"), Some("willow")),
        (Some("\u{202e}wolliw"), Some("wolliw")),
        (Some("wil\u{1b}[2Jlow\n"), Some("wil[2Jlow")),
        (Some(&*long), Some(&long[..120])),
    ] {
        let [atlas, willow] = two_strangers();
        let mut invitation = atlas.invite(Vec::new());
        let code = typed(invitation.code());
        let _at_willow = willow.join(&code, given).await.unwrap();

        assert_eq!(invitation.next().await.unwrap().name(), seen);
    }
}

#[tokio::test(start_paused = true)]
async fn waits_for_the_other_person_to_confirm() {
    let [atlas, willow] = two_strangers();
    let mut invitation = atlas.invite(Vec::new());
    let at_willow = willow.join(&typed(invitation.code()), None).await.unwrap();
    let at_atlas = invitation.next().await.unwrap();

    let mut confirming = Box::pin(at_willow.confirm());
    assert!(timeout(A_WHILE, &mut confirming).await.is_err());

    drop(at_atlas);
    assert!(matches!(confirming.await, Err(JoinError::NotConfirmed)));
}

#[tokio::test(start_paused = true)]
async fn a_code_gives_no_access_by_itself() {
    let [atlas, stranger] = two_strangers();
    let mut invitation = atlas.invite(Vec::new());
    let _at_stranger = stranger
        .join(&typed(invitation.code()), None)
        .await
        .unwrap();
    let _at_atlas = invitation.next().await.unwrap();

    stranger.set_network(only(&[atlas.machine()]));
    sleep(A_WHILE).await;

    assert!(stranger.links().borrow().is_empty());
}

#[tokio::test(start_paused = true)]
async fn refuses_codes_that_are_no_longer_open() {
    let [atlas, willow] = two_strangers();
    let first = atlas.invite(Vec::new());
    let old = typed(first.code());
    let second = atlas.invite(Vec::new());
    let new = typed(second.code());

    assert!(matches!(
        willow.join(&old, None).await,
        Err(JoinError::Ended)
    ));

    drop(second);
    assert!(matches!(
        willow.join(&new, None).await,
        Err(JoinError::Ended)
    ));
}

#[tokio::test(start_paused = true)]
async fn receives_one_machine_at_a_time() {
    let [atlas, willow] = two_strangers();
    let mut invitation = atlas.invite(Vec::new());
    let code = typed(invitation.code());

    let first = willow.join(&code, None).await.unwrap();
    assert!(matches!(
        willow.join(&code, None).await,
        Err(JoinError::Ended)
    ));

    let received = invitation.next().await.unwrap();
    assert_eq!(received.pictures(), first.pictures());
    willow.join(&code, None).await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_machine_that_has_not_shown_the_code_keeps_nobody_out() {
    let network = MemoryNetwork::new();
    let [atlas, orion, willow] = secrets::<3>().map(|secret| network.start(secret.machine()));
    let invitation = atlas.invite(Vec::new());
    let code = typed(invitation.code());
    let one_way = Duration::from_secs(3);
    network.delay(atlas.machine(), orion.machine(), one_way);

    let (slow, quick) = tokio::join!(orion.join(&code, None), async {
        sleep(one_way * 2 + Duration::from_secs(1)).await;
        willow.join(&code, None).await
    });

    assert!(quick.is_ok());
    assert!(matches!(slow, Err(JoinError::Ended)));
}

#[tokio::test(start_paused = true)]
async fn a_replaced_invitation_refuses_the_machine_that_waits() {
    let [atlas, willow] = two_strangers();
    let mut replaced = atlas.invite(Vec::new());
    let waiting = willow.join(&typed(replaced.code()), None).await.unwrap();

    let _new = atlas.invite(Vec::new());

    assert!(replaced.next().await.is_none());

    let confirmed = timeout(A_WHILE, waiting.confirm()).await.unwrap();
    assert!(matches!(confirmed, Err(JoinError::NotConfirmed)));
}

#[test]
fn refuses_text_that_is_not_a_code() {
    for text in [
        "",
        "hello",
        "1.atlas.00112233445566778899aabbccddeeff.",
        "2.atlas.0011.",
        "2.atlas.00112233445566778899aabbccddeeff.nowhere",
    ] {
        assert!(matches!(
            text.parse::<JoinCode>(),
            Err(JoinError::InvalidCode)
        ));
    }
}
