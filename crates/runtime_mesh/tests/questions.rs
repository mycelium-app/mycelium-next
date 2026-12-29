#![allow(clippy::unwrap_used)]

mod common;

use std::time::Duration;

use common::{connected, only};
use runtime_mesh::{MAX_MESSAGE, MemoryNetwork, Mesh, OpenError, Priority};
use runtime_protocol::id::MachineId;
use tokio::{io::AsyncWriteExt, time::timeout};

async fn atlas_and_orion() -> (MemoryNetwork, Mesh, Mesh) {
    let network = MemoryNetwork::new();
    let [atlas, orion] = ["atlas", "orion"].map(|name| network.start(MachineId::new(name)));
    atlas.set_network(only(&[orion.machine()]));
    orion.set_network(only(&[atlas.machine()]));
    connected(&atlas, orion.machine()).await;
    connected(&orion, atlas.machine()).await;

    (network, atlas, orion)
}

#[tokio::test(start_paused = true)]
async fn an_answer_belongs_to_its_question() {
    let (_network, atlas, orion) = atlas_and_orion().await;
    let ask =
        |question: &'static [u8]| atlas.ask(orion.machine(), "votes", Priority::High, question);

    let (one, empty, ()) = tokio::join!(ask(b"one"), ask(b""), async {
        for _ in 0..2 {
            let mut stream = orion.accept().await.stream;
            let mut question = stream.question().await.unwrap();
            question.reverse();
            stream.answer(&question).await.unwrap();
        }
    });

    assert_eq!(one.unwrap(), b"eno");
    assert_eq!(empty.unwrap(), b"");
}

#[tokio::test(start_paused = true)]
async fn a_long_question_can_be_answered_unread() {
    let (_network, atlas, orion) = atlas_and_orion().await;
    let long = vec![0; 32 * 1024 * 1024];

    let (answer, answered) = tokio::join!(
        atlas.ask(orion.machine(), "votes", Priority::High, &long),
        async { orion.accept().await.stream.answer(b"no").await }
    );

    answered.unwrap();
    assert_eq!(answer.unwrap(), b"no");
}

#[tokio::test(start_paused = true)]
async fn no_answer_is_an_error() {
    let (network, atlas, orion) = atlas_and_orion().await;
    let ask = || atlas.ask(orion.machine(), "votes", Priority::High, b"aye?");

    let (unanswered, _) = tokio::join!(ask(), async { drop(orion.accept().await) });
    assert!(matches!(unanswered, Err(OpenError::Lost(_))));

    let (cut_off, _stream) = tokio::join!(ask(), async {
        let incoming = orion.accept().await;
        network.cut(atlas.machine(), orion.machine());
        incoming
    });
    assert!(matches!(cut_off, Err(OpenError::Lost(_))));
}

#[tokio::test(start_paused = true)]
async fn a_question_that_was_given_up_halfway_is_not_taken_for_a_whole_one() {
    let (_network, atlas, orion) = atlas_and_orion().await;
    let long = vec![0; 32 * 1024 * 1024];
    let asking = atlas.ask(orion.machine(), "votes", Priority::High, &long);

    assert!(timeout(Duration::from_secs(1), asking).await.is_err());

    let mut stream = orion.accept().await.stream;
    assert!(stream.question().await.is_err());
}

#[tokio::test(start_paused = true)]
async fn an_answer_stops_when_the_asker_gives_up() {
    let (_network, atlas, orion) = atlas_and_orion().await;
    let asking = atlas.ask(orion.machine(), "snapshot", Priority::Low, b"all");

    let mut stream = tokio::select! {
        _ = asking => unreachable!(),
        incoming = orion.accept() => incoming.stream,
    };

    assert_eq!(stream.question().await.unwrap(), b"all");
    assert!(stream.answer(&vec![0; 32 * 1024 * 1024]).await.is_err());
}

#[tokio::test(start_paused = true)]
async fn refuses_messages_over_the_limit() {
    let (_network, atlas, orion) = atlas_and_orion().await;
    let too_long = vec![0; MAX_MESSAGE + 1];

    let asked = atlas
        .ask(orion.machine(), "votes", Priority::High, &too_long)
        .await;
    assert!(matches!(asked, Err(OpenError::QuestionTooLong)));

    let mut stream = atlas
        .open(orion.machine(), "votes", Priority::High)
        .await
        .unwrap();
    stream.send.write_u32(u32::MAX).await.unwrap();
    assert!(orion.accept().await.stream.question().await.is_err());
}
