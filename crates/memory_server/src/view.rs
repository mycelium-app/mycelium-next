use std::collections::{BTreeMap, BTreeSet};

use memory_protocol::{
    access::{Access, Level},
    contract::{Copied, KnownGroup, Rule, Rules, ToApp},
    memory::{Memory, MemoryId, Place},
    message::{Everything, Update},
};
use serde::Serialize;

use crate::tools::Groups;

/// Runtime takes 1 MiB in one message, and one record holds up to 64 KiB.
const PART: usize = 512 * 1024;

/// What a window that may only see these places knows of.
pub fn visible(everything: &Everything, places: &BTreeSet<Place>) -> Everything {
    let memories = everything.memories.iter();
    let memories = memories.filter(|(_, memory)| places.contains(&memory.filed.place));
    let questions = everything.questions.iter();
    let questions = questions.filter(|(_, question)| {
        let asked = question.ask.memories();
        let mut asked = asked.iter().map(|id| everything.memories.get(id));
        places.contains(&question.place)
            && asked.all(|memory| memory.is_some_and(|memory| places.contains(&memory.filed.place)))
    });
    let tidied = everything.tidied.iter();
    let tidied = tidied.filter(|(_, tidied)| places.contains(&tidied.place));
    Everything {
        memories: memories.map(|(id, memory)| (*id, memory.clone())).collect(),
        questions: questions
            .map(|(id, question)| (*id, question.clone()))
            .collect(),
        tidied: tidied.map(|(id, tidied)| (*id, tidied.clone())).collect(),
        access: everything.access.clone(),
        apps: everything.apps.clone(),
    }
}

/// What one window has been sent.
#[derive(Default)]
pub struct View {
    sent: Everything,
}

impl View {
    /// The next part of what the window does not know yet. `None` once it knows
    /// everything.
    pub fn next(&mut self, visible: &Everything) -> Option<Update> {
        let mut room = PART;
        let sent = &self.sent;
        let update = Update {
            memories: difference(&sent.memories, &visible.memories, &mut room),
            questions: difference(&sent.questions, &visible.questions, &mut room),
            tidied: difference(&sent.tidied, &visible.tidied, &mut room),
            access: (sent.access != visible.access).then(|| visible.access.clone()),
            apps: difference(&sent.apps, &visible.apps, &mut room),
        };
        if update.is_empty() {
            return None;
        }

        self.sent.apply(update.clone());
        Some(update)
    }
}

/// What a connected app keeps of a memory.
pub fn copied(memory: &Memory) -> Copied {
    Copied {
        id: memory.id,
        original: memory.imported,
        text: memory.text.clone(),
        filed: memory.filed.clone(),
        learned: memory.learned,
        checked_at: memory.checked.as_ref().map(|checked| checked.at),
    }
}

/// Those of these places that are not forgotten.
pub fn copies(everything: &Everything, places: &BTreeSet<Place>) -> BTreeMap<MemoryId, Copied> {
    let memories = everything.memories.iter();
    let memories = memories
        .filter(|(_, memory)| memory.forgotten.is_none() && places.contains(&memory.filed.place));
    memories.map(|(id, memory)| (*id, copied(memory))).collect()
}

/// What the agents of each group may do with these places. Without `access`,
/// which is not known then, they may do nothing.
pub fn rules(access: Option<&Access>, groups: &Groups, places: &BTreeSet<Place>) -> Rules {
    let known = groups.iter().map(|(id, group)| KnownGroup {
        id: *id,
        name: group.name.clone(),
        is_here: places.contains(&Place::Group(*id)),
    });
    let agents = groups.keys().copied().map(Some).chain([None]);
    let agents = agents.map(|group| {
        let of = |is_meant: fn(Level) -> bool| -> Vec<Place> {
            let places = places.iter().copied();
            let places = places
                .filter(|place| access.is_some_and(|access| is_meant(access.level(group, *place))));
            places.collect()
        };
        Rule {
            group,
            read: of(|level| level >= Level::Read),
            ask: of(|level| level == Level::AskFirst),
            add: of(|level| level == Level::ReadAndAdd),
        }
    });
    Rules {
        groups: known.collect(),
        agents: agents.collect(),
    }
}

/// What one connected app has been sent.
#[derive(Default)]
pub struct Copies {
    memories: BTreeMap<MemoryId, Copied>,
    rules: Option<Rules>,
}

impl Copies {
    /// The rules if they differ, and then the next part of the memories that
    /// differ. `None` once the app knows everything.
    pub fn next(&mut self, rules: Rules, memories: &BTreeMap<MemoryId, Copied>) -> Option<ToApp> {
        if self.rules.as_ref() != Some(&rules) {
            self.rules = Some(rules.clone());
            return Some(ToApp::Rules(rules));
        }

        let mut room = PART;
        let changed = difference(&self.memories, memories, &mut room);
        if changed.is_empty() {
            return None;
        }

        for (id, memory) in &changed {
            match memory {
                Some(memory) => self.memories.insert(*id, memory.clone()),
                None => self.memories.remove(id),
            };
        }

        Some(ToApp::Update { memories: changed })
    }
}

fn difference<K: Clone + Ord, V: Clone + PartialEq + Serialize>(
    sent: &BTreeMap<K, V>,
    now: &BTreeMap<K, V>,
    room: &mut usize,
) -> BTreeMap<K, Option<V>> {
    const KEY: usize = 50;
    let gone = sent.keys().filter(|key| !now.contains_key(key));
    let gone = gone.map(|key| (key.clone(), None));
    let changed = now
        .iter()
        .filter(|(key, value)| sent.get(key) != Some(value));
    let changed = changed.map(|(key, value)| (key.clone(), Some(value.clone())));
    let next = gone.chain(changed).take_while(|(_, value)| {
        let has_room = *room > 0;
        let value = value.as_ref().map(serde_json::to_string);
        let size = value.map_or(0, |value| value.map_or(0, |value| value.len()));
        *room = room.saturating_sub(KEY + size);
        has_room
    });
    next.collect()
}
