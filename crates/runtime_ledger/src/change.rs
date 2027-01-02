//! What may be changed, and into what. Each function works out the edits from
//! the facts, and gives none if the change was already made, so that repeating
//! one does no harm.

use std::collections::{BTreeMap, BTreeSet};

use runtime_protocol::{
    id::{ChatId, GroupId, MachineId, Term},
    raw::RawJson,
    settings::{PlaceChoice, Role, SettingId},
};

use serde::{Deserialize, Serialize};

use crate::{
    facts::{Chat, Edit, Fact, Facts, Name, NewChat, WhenCutOff},
    records::Limit,
};

/// Why the facts do not allow a change.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(rename_all = "snake_case")]
pub enum Refusal {
    #[error("this machine was removed from the network. Join again as a new machine")]
    MachineRemoved,
    #[error("the network has no such machine")]
    UnknownMachine,
    #[error("this version of Mycelium Runtime cannot read that setting. Update this machine")]
    Unreadable,
    #[error("an arbiter cannot take another role, and no other machine can become one")]
    ArbiterIsSeparate,
    #[error("only control plane nodes and workers can have chats")]
    CannotHoldChats,
    #[error("the machine owns chats. Move them first")]
    OwnsChats,
    #[error("no other control plane node is ready to take over from this one")]
    LastControlPlane,
    #[error("there is no such group")]
    UnknownGroup,
    #[error("the group still has chats")]
    GroupInUse,
    #[error("the secret was changed meanwhile")]
    SecretChanged,
    #[error("there is no such chat")]
    UnknownChat,
    #[error("the chat was deleted")]
    ChatDeleted,
    #[error("the ID already belongs to a chat in another group or with another kind of folder")]
    ChatExists,
    #[error("the chat already exists, and {0} owns it")]
    ChatOwnedBy(MachineId),
    #[error("the chat has had another owner since")]
    OldTerm,
    #[error("the chat's owner may still be running it")]
    OwnerMayBeRunning,
    #[error("Somebody else changed this in the meantime")]
    SettingChanged,
    #[error("a record was changed meanwhile")]
    RecordChanged,
    #[error("{0}")]
    TooLarge(Limit),
    #[error("a key needs at least one character, and no control characters")]
    BadKey,
    #[error("a write names each address once")]
    RepeatedAddress,
    #[error("a write needs at least one change")]
    EmptyWrite,
}

type Edits = Result<Vec<Edit>, Refusal>;

fn one(fact: Fact) -> Edits {
    Ok(vec![Edit::Put(fact)])
}

fn chat(facts: &Facts, id: ChatId) -> Result<&Chat, Refusal> {
    if facts.deleted_chats.contains_key(&id) {
        return Err(Refusal::ChatDeleted);
    }

    facts.chats.get(&id).ok_or(Refusal::UnknownChat)
}

fn can_hold_chats(facts: &Facts, id: &MachineId) -> Result<(), Refusal> {
    if facts.removed_machines.contains(id) {
        return Err(Refusal::MachineRemoved);
    }

    if !facts.has_machine(id) {
        return Err(Refusal::UnknownMachine);
    }

    match facts.machine(id).ok_or(Refusal::Unreadable)?.role {
        Role::ControlPlane | Role::Worker => Ok(()),
        Role::Arbiter | Role::Viewer => Err(Refusal::CannotHoldChats),
    }
}

fn group_moves_chats(facts: &Facts, group: Option<GroupId>) -> Result<bool, Refusal> {
    if !facts.settings.contains_key(&SettingId::Group(group)) {
        return Err(Refusal::UnknownGroup);
    }

    let group = facts.group(group).ok_or(Refusal::Unreadable)?;
    Ok(group.move_when_offline)
}

/// Sets each setting, or removes it if it has no value. Removing a machine
/// refuses its key from now on. One of `voters` has to stay a control plane
/// node, because a new one cannot catch up from nobody. Refuses a change if a
/// setting in `based_on` has another value by now, unless all is as `wanted` already.
pub(crate) fn change_settings(
    facts: &Facts,
    voters: &BTreeSet<MachineId>,
    wanted: &[(SettingId, Option<RawJson>)],
    based_on: &[(SettingId, Option<RawJson>)],
) -> Edits {
    let mut edits = Vec::new();
    let mut after = facts.clone();
    for (id, value) in wanted {
        if after.settings.get(id) == value.as_ref() {
            continue;
        }

        let edit = match (id, value) {
            (SettingId::Machine(machine), None) => Edit::Put(Fact::RemovedMachine(machine.clone())),
            (_, None) => Edit::Remove(Name::Setting(id.clone())),
            (_, Some(value)) => {
                if let SettingId::Machine(machine) = id {
                    may_become(&after, machine, value)?;
                }

                Edit::Put(Fact::Setting(id.clone(), value.clone()))
            }
        };
        after.apply(&edit);
        edits.push(edit);
    }

    let mut seen = based_on.iter();
    let is_as_seen = seen.all(|(id, value)| facts.settings.get(id) == value.as_ref());
    if !edits.is_empty() && !is_as_seen {
        return Err(Refusal::SettingChanged);
    }

    let changes_machines = wanted
        .iter()
        .any(|(id, _)| matches!(id, SettingId::Machine(_)));
    if changes_machines && !control_plane(&after).any(|id| voters.contains(id)) {
        return Err(Refusal::LastControlPlane);
    }

    for (id, _) in wanted {
        let follows = match id {
            SettingId::Group(group) => chats_follow(&after, *group)?,
            SettingId::Machine(machine) if !after.has_machine(machine) => {
                let waiting = after.deleted_chats.iter();
                waiting
                    .filter(|(_, holders)| holders.contains(machine))
                    .map(|(chat, holders)| without_removed(*chat, holders, &after))
                    .chain(chats_without(&after, machine))
                    .collect()
            }
            _ => continue,
        };
        for edit in follows {
            after.apply(&edit);
            edits.push(edit);
        }
    }

    Ok(edits)
}

fn may_become(facts: &Facts, id: &MachineId, value: &RawJson) -> Result<(), Refusal> {
    if facts.removed_machines.contains(id) {
        return Err(Refusal::MachineRemoved);
    }

    let next: runtime_protocol::settings::Machine =
        value.read().map_err(|_| Refusal::Unreadable)?;
    let is_other_program = |now: Role| (now == Role::Arbiter) != (next.role == Role::Arbiter);
    if facts
        .machine(id)
        .is_some_and(|now| is_other_program(now.role))
    {
        return Err(Refusal::ArbiterIsSeparate);
    }

    if next.role == Role::Viewer && facts.chats.values().any(|chat| chat.owner == *id) {
        return Err(Refusal::OwnsChats);
    }

    Ok(())
}

fn chats_follow(after: &Facts, group: Option<GroupId>) -> Edits {
    let mut chats = after
        .chats
        .iter()
        .filter(|(_, chat)| chat.group == group)
        .peekable();
    if chats.peek().is_none() {
        return Ok(Vec::new());
    }

    let moves_chats = group_moves_chats(after, group).map_err(|refusal| match refusal {
        Refusal::UnknownGroup => Refusal::GroupInUse,
        other => other,
    })?;
    Ok(chats
        .filter_map(|(id, now)| {
            let mut next = now.clone();
            follow_switch(after, &mut next, moves_chats);
            (next != *now).then_some(Edit::Put(Fact::Chat(*id, next)))
        })
        .collect())
}

/// An owner that was removed cannot confirm that it stops, so it counts at once.
fn follow_switch(facts: &Facts, chat: &mut Chat, group_moves_chats: bool) {
    let should_stop = group_moves_chats && !chat.stays();
    chat.when_cut_off = match (should_stop, chat.when_cut_off) {
        (false, _) => WhenCutOff::KeepsRunning,
        (true, _) if !facts.has_machine(&chat.owner) => WhenCutOff::Stops,
        (true, WhenCutOff::KeepsRunning) => WhenCutOff::AskedToStop { after: facts.at },
        (true, unchanged) => unchanged,
    };
}

/// Lets a chat run on other machines than the chosen one. A policy that is not protected
/// goes too, because it held only on that machine.
fn clear_machine(chat: &mut Chat) {
    if chat.is_place_protected {
        chat.place.machine = None;
    } else {
        chat.place = PlaceChoice::default();
    }
}

/// Frees the chats that a removed machine owned or that were to run only there.
pub(crate) fn chats_without(facts: &Facts, machine: &MachineId) -> Vec<Edit> {
    let freed = facts.chats.iter().filter_map(|(id, now)| {
        let mut next = now.clone();
        if now.place.machine.as_ref() == Some(machine) {
            clear_machine(&mut next);
        } else if now.owner != *machine {
            return None;
        }

        let moves_chats = group_moves_chats(facts, now.group).unwrap_or(false);
        follow_switch(facts, &mut next, moves_chats);
        (next != *now).then_some(Edit::Put(Fact::Chat(*id, next)))
    });
    freed.collect()
}

fn without_removed(chat: ChatId, holders: &BTreeSet<MachineId>, after: &Facts) -> Edit {
    let left = holders
        .iter()
        .filter(|holder| after.has_machine(holder))
        .cloned()
        .collect();
    still_deleting(chat, left)
}

fn still_deleting(chat: ChatId, left: BTreeSet<MachineId>) -> Edit {
    if left.is_empty() {
        Edit::Remove(Name::Chat(chat))
    } else {
        Edit::Put(Fact::DeletedChat(chat, left))
    }
}

pub(crate) fn set_secret(
    facts: &Facts,
    name: &str,
    replaces: Option<&str>,
    next: Option<&str>,
) -> Edits {
    let now = facts.secrets.get(name).map(String::as_str);
    if now == next {
        return Ok(Vec::new());
    }

    if replaces.is_some() && replaces != now {
        return Err(Refusal::SecretChanged);
    }

    match next {
        Some(next) => one(Fact::Secret(name.to_owned(), next.to_owned())),
        None => Ok(vec![Edit::Remove(Name::Secret(name.to_owned()))]),
    }
}

/// Creating a chat again changes nothing, except its kind of folder as long as no other
/// machine ever had it: its owner may have stopped before it saved the chat.
pub(crate) fn create_chat(
    facts: &Facts,
    id: ChatId,
    new: &NewChat,
    is_place_protected: bool,
    owner: &MachineId,
) -> Edits {
    if facts.deleted_chats.contains_key(&id) {
        return Err(Refusal::ChatDeleted);
    }

    if let Some(now) = facts.chats.get(&id) {
        if now.owner != *owner {
            return Err(Refusal::ChatOwnedBy(now.owner.clone()));
        }

        if now.group != new.group {
            return Err(Refusal::ChatExists);
        }

        let is_same_kind = now.has_folder.is_none()
            || new.has_folder.is_none()
            || now.has_folder == new.has_folder;
        if is_same_kind {
            return Ok(Vec::new());
        }

        let is_only_here = now.term == Term::FIRST && now.holders.iter().eq([owner]);
        if !is_only_here {
            return Err(Refusal::ChatExists);
        }

        let mut next = now.clone();
        next.has_folder = new.has_folder;
        return one(Fact::Chat(id, next));
    }

    can_hold_chats(facts, owner)?;
    let mut chat = Chat {
        group: new.group,
        owner: owner.clone(),
        term: Term::FIRST,
        holders: BTreeSet::from([owner.clone()]),
        keeps_working_offline: false,
        has_folder: new.has_folder,
        place: new.place.clone(),
        is_place_protected,
        answers_since: None,
        when_cut_off: WhenCutOff::KeepsRunning,
    };
    chat.when_cut_off = for_new_owner(group_moves_chats(facts, new.group)? && !chat.stays());
    one(Fact::Chat(id, chat))
}

fn for_new_owner(moves: bool) -> WhenCutOff {
    if moves {
        WhenCutOff::Stops
    } else {
        WhenCutOff::KeepsRunning
    }
}

pub(crate) fn record_folder_kinds(facts: &Facts, kinds: &BTreeMap<ChatId, bool>) -> Vec<Edit> {
    let unknown = kinds.iter().filter_map(|(id, has_folder)| {
        let now = facts.chats.get(id).filter(|now| now.has_folder.is_none())?;
        let mut next = now.clone();
        next.has_folder = Some(*has_folder);
        Some(Edit::Put(Fact::Chat(*id, next)))
    });
    unknown.collect()
}

pub(crate) fn set_keeps_working_offline(facts: &Facts, id: ChatId, keeps: bool) -> Edits {
    let now = chat(facts, id)?;
    if now.keeps_working_offline == keeps {
        return Ok(Vec::new());
    }

    let mut next = now.clone();
    next.keeps_working_offline = keeps;
    follow_switch(facts, &mut next, group_moves_chats(facts, now.group)?);
    one(Fact::Chat(id, next))
}

pub(crate) fn set_place(
    facts: &Facts,
    id: ChatId,
    place: &PlaceChoice,
    is_protected: bool,
) -> Edits {
    let now = chat(facts, id)?;
    if now.place == *place && now.is_place_protected == is_protected {
        return Ok(Vec::new());
    }

    let mut next = now.clone();
    next.place = place.clone();
    next.is_place_protected = is_protected;
    follow_switch(facts, &mut next, group_moves_chats(facts, now.group)?);
    one(Fact::Chat(id, next))
}

/// Records that a machine is about to receive a copy.
pub(crate) fn add_holder(facts: &Facts, id: ChatId, holder: &MachineId) -> Edits {
    let now = chat(facts, id)?;
    can_hold_chats(facts, holder)?;
    if now.holders.contains(holder) {
        return Ok(Vec::new());
    }

    let mut next = now.clone();
    next.holders.insert(holder.clone());
    one(Fact::Chat(id, next))
}

/// What a new owner changes beside who runs the chat.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NewOwner {
    /// Whether what a person allowed for the whole chat goes along.
    pub keeps_answers: bool,
    /// Whether the chat no longer runs only on the machine that was chosen for it. A
    /// protected policy stays, and so does who may change it. Any other policy goes with
    /// the machine.
    pub clears_machine: bool,
}

/// Gives the chat a new owner. The caller knows that the owner of `term` no
/// longer runs it.
pub(crate) fn change_owner(
    facts: &Facts,
    id: ChatId,
    term: Term,
    owner: &MachineId,
    with: NewOwner,
) -> Edits {
    let now = chat(facts, id)?;
    if now.term == term.next() && now.owner == *owner {
        return Ok(Vec::new());
    }

    if now.term != term {
        return Err(Refusal::OldTerm);
    }

    can_hold_chats(facts, owner)?;
    let mut next = now.clone();
    next.owner = owner.clone();
    next.term = term.next();
    if !with.keeps_answers {
        next.answers_since = Some(next.term);
    }

    if with.clears_machine {
        clear_machine(&mut next);
    }

    next.holders.insert(owner.clone());
    next.when_cut_off = for_new_owner(group_moves_chats(facts, now.group)? && !next.stays());
    one(Fact::Chat(id, next))
}

pub(crate) fn delete_chat(facts: &Facts, id: ChatId) -> Edits {
    if facts.deleted_chats.contains_key(&id) {
        return Ok(Vec::new());
    }

    let holders = chat(facts, id)?
        .holders
        .iter()
        .filter(|holder| facts.has_machine(holder))
        .chain(control_plane(facts))
        .cloned()
        .collect();
    one(Fact::DeletedChat(id, holders))
}

/// Records that a machine has no copy of a deleted chat any more.
pub(crate) fn confirm_deleted(facts: &Facts, id: ChatId, holder: &MachineId) -> Edits {
    let Some(holders) = facts.deleted_chats.get(&id) else {
        return Ok(Vec::new());
    };
    let mut left = holders.clone();
    if left.remove(holder) {
        Ok(vec![still_deleting(id, left)])
    } else {
        Ok(Vec::new())
    }
}

/// Records which chats the owner now stops when it is cut off, given the last
/// state of the ledger it has seen.
pub(crate) fn note_obeyed(facts: &Facts, owner: &MachineId, seen: u64) -> Edits {
    let obeys = |chat: &Chat| {
        let has_seen_it = match chat.when_cut_off {
            WhenCutOff::AskedToStop { after } => seen > after,
            WhenCutOff::KeepsRunning | WhenCutOff::Stops => false,
        };
        chat.owner == *owner && has_seen_it
    };
    Ok(facts
        .chats
        .iter()
        .filter(|(_, chat)| obeys(chat))
        .map(|(id, chat)| {
            let mut next = chat.clone();
            next.when_cut_off = WhenCutOff::Stops;
            Edit::Put(Fact::Chat(*id, next))
        })
        .collect())
}

fn control_plane(facts: &Facts) -> impl Iterator<Item = &MachineId> {
    facts
        .machines()
        .filter(|(_, machine)| {
            machine
                .as_ref()
                .is_some_and(|machine| machine.role == Role::ControlPlane)
        })
        .map(|(id, _)| id)
}
