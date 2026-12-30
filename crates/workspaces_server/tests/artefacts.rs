#![allow(clippy::unwrap_used)]

#[allow(dead_code)]
#[path = "support/world.rs"]
mod world;

use runtime_client::app::testing::group;
use runtime_protocol::settings::Role;
use serde_json::{Value, json};
use workspaces_protocol::{
    message::{Reply, Request, ToWindow, What},
    record::{Item, Key},
};
use world::World;

#[tokio::test]
async fn an_old_sign_in_becomes_a_mark_that_the_window_can_forget() {
    let world = World::new();
    let willow = world.runtime.add_machine("willow", Role::Worker);
    let both = [&world.atlas, &willow];
    world.runtime.set_group(None, group("No Group", both));
    let store = world.store_on(&willow).in_no_group();
    let mut window = world.window().await;
    window.ask(Request::Follow).await.unwrap();
    let own = Key::Artefacts(world.atlas.clone());
    let other = Key::Artefacts(willow.clone());

    let old = json!({ "address": "https://artefacts.example.com", "token": "old-token" });
    store.write(&own, &old).await;
    store.write(&other, &old).await;

    let mut heard = Vec::new();
    let mut marked = Vec::new();
    while !(marked.contains(&own) && marked.contains(&other)) {
        let message = window.next().await;
        if let ToWindow::Item {
            key,
            item: Item::HadArtefactsSignIn,
            ..
        } = &message
        {
            marked.push(key.clone());
        }

        heard.push(message);
    }

    assert_eq!(store.read(&own).await, Value::Bool(true));
    assert_eq!(store.read(&other).await, Value::Bool(true));
    heard.extend(window.everything().await);
    assert!(!format!("{heard:?}").contains("old-token"));

    let machine = world.atlas.clone();
    let forget = What::ForgetArtefactsSignIn { machine };
    let change = workspaces_protocol::message::Change {
        group: None,
        what: forget,
    };
    assert_eq!(window.ask(Request::Change(change)).await, Ok(Reply::Done));

    let is_gone =
        |message: &ToWindow| matches!(message, ToWindow::Gone { group: None, key } if *key == own);
    while !is_gone(&window.next().await) {}
}
