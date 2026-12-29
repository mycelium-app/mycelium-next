use std::collections::{BTreeMap, BTreeSet};

use memory_protocol::{
    memory::Place,
    message::{Everything, Update},
};
use serde::Serialize;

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
        };
        if update.is_empty() {
            return None;
        }

        self.sent.apply(update.clone());
        Some(update)
    }
}

fn difference<K: Copy + Ord, V: Clone + PartialEq + Serialize>(
    sent: &BTreeMap<K, V>,
    now: &BTreeMap<K, V>,
    room: &mut usize,
) -> BTreeMap<K, Option<V>> {
    const KEY: usize = 50;
    let gone = sent.keys().filter(|key| !now.contains_key(key));
    let gone = gone.map(|key| (*key, None));
    let changed = now
        .iter()
        .filter(|(key, value)| sent.get(key) != Some(value));
    let changed = changed.map(|(key, value)| (*key, Some(value.clone())));
    let next = gone.chain(changed).take_while(|(_, value)| {
        let has_room = *room > 0;
        let value = value.as_ref().map(serde_json::to_string);
        let size = value.map_or(0, |value| value.map_or(0, |value| value.len()));
        *room = room.saturating_sub(KEY + size);
        has_room
    });
    next.collect()
}
