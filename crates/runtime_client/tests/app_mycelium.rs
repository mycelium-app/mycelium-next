#![allow(clippy::unwrap_used)]

use runtime_client::app::{
    FromMycelium, RequestError, Runtime,
    testing::{PretendRuntime, pretend},
};
use runtime_protocol::{
    app::{self, ChannelId, Event},
    command::{Command, ErrorReason, FromServer},
    id::{AppId, GroupId, MachineId},
    mycelium::Reading,
    settings::Role,
};

/// The server of an app on atlas, and a window's channel to it.
async fn asked_by_a_window_on(
    runtime: &PretendRuntime,
    atlas: &MachineId,
    machine: &MachineId,
) -> (Runtime, ChannelId) {
    let app = AppId::new("swarm");
    let (server, mut messages) = runtime.start_server(&app, atlas);
    let (window, _) = runtime.open_window(machine);
    let open = app::Command::OpenChannel {
        app,
        machine: Some(atlas.clone()),
    };
    window.request(Command::App(open)).await.unwrap();
    loop {
        let message = messages.recv().await.unwrap();
        if let FromServer::App(Event::ChannelOpened { channel, .. }) = message {
            return (server, channel);
        }
    }
}

#[tokio::test]
async fn a_long_document_of_mycelium_arrives_whole() {
    let runtime = pretend();
    let atlas = runtime.add_machine("atlas", Role::ControlPlane);
    let (server, channel) = asked_by_a_window_on(&runtime, &atlas, &atlas).await;
    let document: Vec<u8> = (0..100_000_u32).flat_map(u32::to_le_bytes).collect();
    let given = document.clone();
    runtime.answer_mycelium_with(move |reading| {
        assert_eq!(*reading, Reading::Duties);
        FromMycelium::Gave(given.clone())
    });

    let read = server.read_mycelium(channel, Reading::Duties).await;
    assert_eq!(read.unwrap(), FromMycelium::Gave(document));
}

#[tokio::test]
async fn an_empty_file_of_mycelium_is_read_too() {
    let runtime = pretend();
    let atlas = runtime.add_machine("atlas", Role::ControlPlane);
    let (server, channel) = asked_by_a_window_on(&runtime, &atlas, &atlas).await;
    runtime.answer_mycelium_with(|_| FromMycelium::Gave(Vec::new()));

    let read = server.read_mycelium(channel, Reading::Duties).await;
    assert_eq!(read.unwrap(), FromMycelium::Gave(Vec::new()));
}

#[tokio::test]
async fn an_app_hears_that_a_person_has_to_sign_in_or_update_mycelium() {
    let runtime = pretend();
    let atlas = runtime.add_machine("atlas", Role::ControlPlane);
    let (server, channel) = asked_by_a_window_on(&runtime, &atlas, &atlas).await;
    let group = GroupId::generate();

    let read = server.read_mycelium(channel, Reading::Duties).await;
    assert_eq!(read.unwrap(), FromMycelium::SignedOut);
    let made = server.make_group_of_mycelium(channel, group).await;
    assert_eq!(made.unwrap(), FromMycelium::SignedOut);

    runtime.answer_mycelium_with(|_| FromMycelium::TooOld);
    let read = server.read_mycelium(channel, Reading::Duties).await;
    assert_eq!(read.unwrap(), FromMycelium::TooOld);
}

#[tokio::test]
async fn a_group_of_mycelium_is_made_once_and_opens_to_the_machine() {
    let runtime = pretend();
    let atlas = runtime.add_machine("atlas", Role::ControlPlane);
    let (server, channel) = asked_by_a_window_on(&runtime, &atlas, &atlas).await;
    runtime.answer_mycelium_with(|_| FromMycelium::Gave(Vec::new()));
    let group = GroupId::generate();
    assert!(!server.may_open(None, Some(group)).await.unwrap());

    for _ in 0..2 {
        let made = server.make_group_of_mycelium(channel, group).await;
        assert_eq!(made.unwrap(), FromMycelium::Gave(()));
        assert!(server.may_open(None, Some(group)).await.unwrap());
    }
}

#[tokio::test]
async fn a_window_on_another_machine_cannot_import() {
    let runtime = pretend();
    let atlas = runtime.add_machine("atlas", Role::ControlPlane);
    let orion = runtime.add_machine("orion", Role::Worker);
    let (server, channel) = asked_by_a_window_on(&runtime, &atlas, &orion).await;
    runtime.answer_mycelium_with(|_| FromMycelium::Gave(Vec::new()));

    let read = server.read_mycelium(channel, Reading::Duties).await;
    let Err(RequestError::Refused(refused)) = read else {
        panic!("{read:?} is not refused");
    };
    assert_eq!(refused.reason, ErrorReason::NotAllowed);
}
