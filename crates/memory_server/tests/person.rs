#![allow(clippy::unwrap_used)]

mod support;

use memory_protocol::{
    memory::{By, Changed, Learned, MemoryId, Place},
    message::{Answer, Imported, Request, Update},
    person,
};
use runtime_protocol::id::{ChatId, Timestamp};
use serde_json::json;
use support::{DAY, World, filed};

#[test]
fn editing_keeps_the_earlier_text_and_drops_what_was_checked_about_it() {
    let mut world = World::new();
    let work = world.work;
    let id = world.add(Place::Group(work), "Start the queue first.");
    let check = json!({ "id": id.to_string() });
    world.call(Some(work), "check_memory", check);
    let edit = world.edit(
        id,
        "Start the queue first, or the tests stop.",
        filed(Place::Group(work), "harbour", "Testing"),
    );

    world.person(edit.clone()).unwrap();
    world.person(edit).unwrap();

    let memory = world.memory(id);
    assert_eq!(memory.checked, None);
    assert_eq!(memory.changes.len(), 1);
    let before = "Start the queue first.".to_owned();
    assert_eq!(memory.changes[0].what, Changed::Text { before });
}

#[test]
fn an_edit_never_undoes_what_somebody_else_corrected_meanwhile() {
    let mut world = World::new();
    let work = Place::Group(world.work);
    let id = world.add(work, "The port is 4100.");
    let new_text = world.edit(id, "The port is 1.", filed(work, "harbour", "Testing"));
    let new_heading = world.edit(id, "The port is 4100.", filed(work, "harbour", "Ports"));
    let version = world.version(id);
    let arguments =
        json!({ "id": id.to_string(), "text": "The port is 4200.", "version": version });
    world.call(Some(world.work), "change_memory", arguments);

    let refused = world.person(new_text).unwrap_err().to_string();
    world.person(new_heading).unwrap();

    assert!(refused.starts_with("This memory was changed"), "{refused}");
    let memory = world.memory(id);
    assert_eq!(memory.text, "The port is 4200.");
    assert_eq!(memory.filed.heading, "Ports");
}

#[test]
fn an_edit_without_text_or_subject_says_what_to_enter() {
    let mut world = World::new();
    let work = Place::Group(world.work);
    let id = world.add(work, "Start the queue first.");
    let mut edit = |text: &str, subject: &str| {
        let filed = filed(work, subject, "Testing");
        let edit = world.edit(id, text, filed);
        world.person(edit).unwrap_err().to_string()
    };

    assert_eq!(edit(" ", "harbour"), "Enter what agents should know");
    assert_eq!(edit("Start it.", " "), "Enter a subject");
}

#[test]
fn a_repeated_request_changes_nothing_more() {
    let mut world = World::new();
    let place = Place::Group(world.work);
    let id = MemoryId::generate();
    let requests = [
        Request::Add {
            id,
            text: "The port is 4100.".to_owned(),
            filed: filed(place, "harbour", "Testing"),
        },
        Request::Forget { ids: vec![id] },
        Request::BringBack { id },
        Request::RenameSubject {
            place,
            from: "harbour".to_owned(),
            to: "Harbour".to_owned(),
        },
    ];

    for request in requests {
        world.person(request.clone()).unwrap();
        let after = world.everything.clone();
        world.now.0 += 1;
        world.person(request).unwrap();
        assert_eq!(world.everything, after);
    }
}

#[test]
fn an_import_keeps_who_learned_it_and_a_second_one_changes_nothing() {
    let mut world = World::new();
    let place = Place::Group(world.work);
    let learned = Learned {
        at: Timestamp(1_700_000_000_000),
        by: By::Agent(ChatId::generate()),
        said_by_person: false,
    };
    let imported = ["The port is 4100.", "The queue is slow."].map(|text| Imported {
        id: MemoryId::generate(),
        original: MemoryId::generate(),
        text: text.to_owned(),
        filed: filed(place, "harbour", "Not sorted yet"),
        learned,
        updated: None,
    });
    let [edited, forgotten] = [imported[0].id, imported[1].id];
    let import = Request::Import {
        memories: imported.to_vec(),
    };
    let again = imported.map(|memory| Imported {
        id: MemoryId::generate(),
        ..memory
    });
    let again = Request::Import {
        memories: again.to_vec(),
    };

    world.person(import.clone()).unwrap();
    assert_eq!(world.memory(edited).learned, learned);
    let edit = world.edit(
        edited,
        "The port is 4200.",
        filed(place, "harbour", "Testing"),
    );
    world.person(edit).unwrap();
    let forget = Request::Forget {
        ids: vec![forgotten],
    };
    world.person(forget).unwrap();
    let after = world.everything.clone();
    world.person(import).unwrap();
    world.person(again).unwrap();

    assert_eq!(world.everything, after);
}

#[test]
fn subjects_that_differ_only_in_case_become_one_in_an_import() {
    let mut world = World::new();
    let place = Place::Group(world.work);
    let learned = Learned {
        at: world.now,
        by: By::Person,
        said_by_person: false,
    };
    let imported = ["Harbour", "harbour"].map(|subject| Imported {
        id: MemoryId::generate(),
        original: MemoryId::generate(),
        text: format!("Written down in {subject}."),
        filed: filed(place, subject, "Testing"),
        learned,
        updated: None,
    });
    let memories = imported.to_vec();

    world.person(Request::Import { memories }).unwrap();

    let subjects = imported.map(|memory| world.memory(memory.id).filed.subject.as_str());
    assert_eq!(subjects, ["Harbour", "Harbour"]);
}

#[test]
fn an_answer_to_a_question_that_is_gone_is_refused() {
    let mut world = World::new();
    let work = world.work;
    let id = world.add(Place::Group(work), "The port is 4010.");
    let report = json!({ "id": id.to_string(), "reason": "It moved." });
    world.call(Some(work), "report_outdated", report);
    let question = world.only_question().id;
    let answer = Answer::Forget;
    let answer = Request::Answer { question, answer };
    world.person(answer.clone()).unwrap();

    let refused = world.person(answer).unwrap_err().to_string();

    assert!(
        refused.starts_with("This question was settled"),
        "{refused}"
    );
}

#[test]
fn keeping_one_of_two_that_disagree_forgets_the_other() {
    let mut world = World::new();
    let work = world.work;
    let old = world.add(Place::Group(work), "The server uses port 4010.");
    let new = world.add(Place::Group(work), "The server uses port 4100.");
    let report = json!({
        "first": { "id": old.to_string(), "label": "4010" },
        "second": { "id": new.to_string(), "label": "4100", "note": "Its settings say 4100." },
    });
    world.call(Some(work), "report_disagreement", report);
    let question = world.only_question().id;
    let answer = Answer::Keep(new);

    world.person(Request::Answer { question, answer }).unwrap();

    assert!(world.memory(old).forgotten.is_some());
    assert!(world.memory(new).checked.is_some());
    assert!(world.everything.questions.is_empty());
}

#[test]
fn an_answer_to_another_kind_of_question_is_refused() {
    let mut world = World::new();
    let work = world.work;
    let id = world.add(Place::Group(work), "Drop the old login page.");
    let report = json!({ "id": id.to_string(), "reason": "It was removed." });
    world.call(Some(work), "report_outdated", report);
    let question = world.only_question().id;
    let answer = Answer::Allow;

    let reply = world.person(Request::Answer { question, answer });

    assert!(reply.is_err());
    assert_eq!(world.memory(id).filed.place, Place::Group(work));
    assert_eq!(world.only_question().id, question);
}

#[test]
fn a_question_goes_away_when_its_memory_changes() {
    let mut world = World::new();
    let work = world.work;
    let id = world.add(Place::Group(work), "Drop the old login page.");
    let report = json!({ "id": id.to_string(), "reason": "It was removed." });
    world.call(Some(work), "report_outdated", report);

    world.person(Request::Forget { ids: vec![id] }).unwrap();

    assert!(world.everything.questions.is_empty());
}

#[test]
fn joining_a_subject_with_another_moves_all_of_it_within_its_group() {
    let mut world = World::new();
    let (work, home) = (Place::Group(world.work), Place::Group(world.home));
    let moved = world.add(work, "The port is 4100.");
    let elsewhere = world.add(home, "The port is 8080.");
    let id = MemoryId::generate();
    let text = "It is slow.".to_owned();
    let filed = filed(work, "ledger", "Testing");
    world.person(Request::Add { id, text, filed }).unwrap();

    let rename = Request::RenameSubject {
        place: work,
        from: "harbour".to_owned(),
        to: "Ledger".to_owned(),
    };
    world.person(rename).unwrap();

    assert_eq!(world.memory(moved).filed.subject, "ledger");
    assert_eq!(world.memory(elsewhere).filed.subject, "harbour");
}

#[test]
fn a_question_about_a_forgotten_memory_is_deleted_when_forgetting_stopped_halfway() {
    let mut world = World::new();
    let work = world.work;
    let id = world.add(Place::Group(work), "Drop the old login page.");
    let report = json!({ "id": id.to_string(), "reason": "It was removed." });
    world.call(Some(work), "report_outdated", report);
    let open = memory_server::expire(&world.everything, world.now);
    let forget = Request::Forget { ids: vec![id] };
    let mut forgotten = person::update(&world.everything, forget, world.now).unwrap();
    forgotten.questions.clear();
    world.apply(forgotten);

    let stale = memory_server::expire(&world.everything, world.now);

    assert_eq!(open, Update::default());
    world.apply(stale);
    assert!(world.everything.questions.is_empty());
    assert!(world.everything.memories.contains_key(&id));
}

#[test]
fn a_forgotten_memory_is_deleted_for_good_after_30_days() {
    let mut world = World::new();
    let id = world.add(Place::EveryGroup, "atlas is slow.");
    world.person(Request::Forget { ids: vec![id] }).unwrap();

    world.now.0 += 30 * DAY - 1;
    let early = memory_server::expire(&world.everything, world.now);
    world.now.0 += 1;
    let due = memory_server::expire(&world.everything, world.now);

    assert_eq!(early, Update::default());
    world.everything.apply(due);
    assert!(world.everything.memories.is_empty());
}
