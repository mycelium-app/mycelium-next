//! Connected apps, and what the server and older windows send each other.

#![allow(clippy::unwrap_used)]

use memory_protocol::{
    connected::AppKey,
    contract::{CONTRACT, FromApp},
    draft::Draft,
    memory::{By, Filed, Forgotten, Learned, MemoryId, Place},
    message::{Everything, Imported, Request, Update},
    person,
};
use runtime_protocol::{
    id::{ChatId, Timestamp},
    mcp::Secret,
};
use serde_json::{from_value, json};

#[test]
fn what_an_older_version_sends_is_still_read() {
    let everything = json!({ "memories": {}, "questions": {}, "tidied": {}, "access": {} });
    let update = json!({ "memories": {}, "questions": {}, "tidied": {}, "access": null });
    let imported = json!({
        "id": MemoryId::generate(),
        "original": MemoryId::generate(),
        "text": "The port is 4100.",
        "filed": { "place": "every_group", "subject": "harbour", "heading": "Testing" },
        "learned": { "at": 1, "by": "person", "said_by_person": false },
    });

    let everything: Everything = from_value(everything).unwrap();
    let update: Update = from_value(update).unwrap();
    let imported: Imported = from_value(imported).unwrap();

    assert_eq!(everything, Everything::default());
    assert_eq!(update, Update::default());
    assert_eq!(imported.updated, None);
}

#[test]
fn the_token_of_an_app_never_shows_in_what_is_printed() {
    let connect = FromApp::Connect {
        contract: CONTRACT,
        app: "Mycelium".to_owned(),
        address: "mycelium.example.com".to_owned(),
        token: Secret::new("an-invented-token"),
        ask: true,
    };

    let printed = format!("{connect:?}");

    assert!(!printed.contains("an-invented-token"), "{printed}");
}

#[test]
fn the_key_of_an_app_is_64_lower_case_hex_digits() {
    let key = "0a".repeat(32);

    assert_eq!(key.parse::<AppKey>().unwrap().to_string(), key);
    for wrong in ["0A".repeat(32), "0a".repeat(31), "0g".repeat(32)] {
        assert!(wrong.parse::<AppKey>().is_err(), "{wrong}");
    }
}

fn imported(original: MemoryId, text: &str, updated: u64) -> Imported {
    Imported {
        id: MemoryId::generate(),
        original,
        text: text.to_owned(),
        filed: Filed {
            place: Place::EveryGroup,
            subject: "harbour".to_owned(),
            heading: "Testing".to_owned(),
        },
        learned: Learned {
            at: Timestamp(10),
            by: By::Agent(ChatId::generate()),
            said_by_person: false,
        },
        updated: Some(Timestamp(updated)),
    }
}

fn import(everything: &mut Everything, memory: Imported) {
    let request = Request::Import {
        memories: vec![memory],
    };
    let update = person::update(everything, request, Timestamp(100)).unwrap();
    everything.apply(update);
}

fn texts(everything: &Everything) -> Vec<&str> {
    let memories = everything.memories.values();
    memories.map(|memory| memory.text.as_str()).collect()
}

#[test]
fn a_memory_is_known_by_the_id_it_had_there_and_by_its_own() {
    let original = MemoryId::generate();
    let mut everything = Everything::default();
    import(&mut everything, imported(original, "Port 4100.", 10));
    let own = *everything.memories.keys().next().unwrap();

    import(&mut everything, imported(original, "Port 4100.", 10));
    import(&mut everything, imported(own, "Port 4100.", 10));

    assert_eq!(texts(&everything), ["Port 4100."]);
}

#[test]
fn a_newer_text_replaces_the_one_here_and_an_older_one_does_not() {
    let original = MemoryId::generate();
    let mut everything = Everything::default();
    import(&mut everything, imported(original, "Port 4100.", 10));

    import(&mut everything, imported(original, "Port 1.", 10));
    assert_eq!(texts(&everything), ["Port 4100."]);

    import(&mut everything, imported(original, "Port 4200.", 20));
    assert_eq!(texts(&everything), ["Port 4200."]);
    let memory = everything.memories.values().next().unwrap();
    assert_eq!(memory.changes.len(), 1);
}

#[test]
fn a_forgotten_memory_stays_forgotten() {
    let original = MemoryId::generate();
    let mut everything = Everything::default();
    import(&mut everything, imported(original, "Port 4100.", 10));
    for memory in everything.memories.values_mut() {
        memory.forgotten = Some(Forgotten {
            at: Timestamp(50),
            by: By::Person,
            reason: None,
        });
    }

    let before = everything.clone();
    import(&mut everything, imported(original, "Port 4200.", 200));

    assert_eq!(everything, before);
}

#[test]
fn an_import_goes_by_when_the_text_was_changed_there_and_not_by_when_it_arrived() {
    let original = MemoryId::generate();
    let mut everything = Everything::default();
    import(&mut everything, imported(original, "Port 4300.", 30));

    import(&mut everything, imported(original, "Port 4200.", 20));
    assert_eq!(texts(&everything), ["Port 4300."]);

    import(&mut everything, imported(original, "Port 4400.", 40));
    import(&mut everything, imported(original, "Port 4500.", 50));
    assert_eq!(texts(&everything), ["Port 4500."]);
}

#[test]
fn a_text_that_was_rewritten_here_stays_until_there_is_a_newer_one_there() {
    let original = MemoryId::generate();
    let mut everything = Everything::default();
    import(&mut everything, imported(original, "Port 4100.", 10));
    let id = *everything.memories.keys().next().unwrap();
    let mut draft = Draft::new(&everything, Timestamp(100), By::Person);
    draft.change_text(id, "Port 5000.").unwrap();
    let update = draft.finish();
    everything.apply(update);

    import(&mut everything, imported(original, "Port 4200.", 90));
    assert_eq!(texts(&everything), ["Port 5000."]);

    import(&mut everything, imported(original, "Port 4300.", 110));
    assert_eq!(texts(&everything), ["Port 4300."]);
}

#[test]
fn a_text_that_was_changed_there_and_back_is_not_replaced_by_the_one_between() {
    let original = MemoryId::generate();
    let mut everything = Everything::default();
    import(&mut everything, imported(original, "Port 4100.", 10));
    import(&mut everything, imported(original, "Port 4100.", 30));

    import(&mut everything, imported(original, "Port 4200.", 20));

    assert_eq!(texts(&everything), ["Port 4100."]);
}
