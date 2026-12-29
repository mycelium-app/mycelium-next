use memory_protocol::{
    access::{Access, Level},
    memory::Place,
};
use runtime_protocol::id::GroupId;

#[test]
fn a_new_group_adds_to_its_own_memories_reads_the_shared_ones_and_no_others() {
    let (work, home) = (GroupId::generate(), GroupId::generate());
    let access = Access::default();

    assert_eq!(
        access.level(Some(work), Place::Group(work)),
        Level::ReadAndAdd
    );
    assert_eq!(access.level(Some(work), Place::EveryGroup), Level::Read);
    assert_eq!(
        access.level(Some(work), Place::Group(home)),
        Level::NoAccess
    );
}

#[test]
fn chats_in_no_group_only_read_the_shared_memories() {
    let access = Access::default();

    assert_eq!(access.level(None, Place::EveryGroup), Level::Read);
    assert_eq!(
        access.level(None, Place::Group(GroupId::generate())),
        Level::NoAccess
    );
}

#[test]
fn a_choice_holds_for_one_group_and_one_place() {
    let (work, home) = (GroupId::generate(), GroupId::generate());
    let mut access = Access::default();

    access.set(Some(home), Place::Group(work), Level::AskFirst);

    assert_eq!(
        access.level(Some(home), Place::Group(work)),
        Level::AskFirst
    );
    assert_eq!(
        access.level(Some(work), Place::Group(home)),
        Level::NoAccess
    );
    assert_eq!(access.level(None, Place::Group(work)), Level::NoAccess);
}

#[test]
fn a_choice_that_equals_the_default_is_not_kept() {
    let work = GroupId::generate();
    let mut access = Access::default();
    access.set(Some(work), Place::EveryGroup, Level::NoAccess);

    access.set(Some(work), Place::EveryGroup, Level::Read);

    assert_eq!(access, Access::default());
}
