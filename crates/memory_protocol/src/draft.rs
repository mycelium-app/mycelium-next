//! Changes to memories, by a person or an agent, and what a memory has to be.

use std::collections::BTreeSet;

use runtime_protocol::id::{ChatId, Timestamp};

use crate::{
    contract::Outcome,
    memory::{
        Ask, By, Change, Changed, Checked, Filed, Forgotten, Learned, Memory, MemoryId, Place,
        Question, QuestionId, Tidied, TidiedId, Tidying, Used, UsedIn,
    },
    message::{Everything, Imported, Update, Written},
};

const LONGEST_TEXT: usize = 4000;
const LONGEST_NAME: usize = 80;
/// In bytes. A record of the store holds 64 KiB, also of text that JSON escapes.
const LONGEST_HISTORY: usize = 20_000;
/// Where an imported memory is listed until somebody sorts it.
const IMPORTED_HEADING: &str = "Not sorted yet";
const NO_PROJECT: &str = "From Mycelium";

/// Why something was not done, and what to do instead.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("{0}")]
pub struct Problem(pub String);

impl From<&str> for Problem {
    fn from(message: &str) -> Self {
        Self(message.to_owned())
    }
}

/// A new memory, before it is known whether it can be saved.
pub struct New {
    pub id: MemoryId,
    pub text: String,
    pub filed: Filed,
    pub said_by_person: bool,
    pub learned_at: Timestamp,
}

/// Changes that somebody makes together. Later ones see the earlier ones.
pub struct Draft<'a> {
    everything: &'a Everything,
    update: Update,
    now: Timestamp,
    by: By,
}

impl<'a> Draft<'a> {
    pub fn new(everything: &'a Everything, now: Timestamp, by: By) -> Self {
        Self {
            everything,
            update: Update::default(),
            now,
            by,
        }
    }

    pub fn finish(self) -> Update {
        self.update
    }

    /// Also one that is forgotten.
    pub fn memory(&self, id: MemoryId) -> Option<&Memory> {
        match self.update.memories.get(&id) {
            Some(changed) => changed.as_ref(),
            None => self.everything.memories.get(&id),
        }
    }

    pub fn add(&mut self, new: New) -> Result<(), Problem> {
        let learned = Learned {
            at: new.learned_at,
            by: self.by,
            said_by_person: new.said_by_person,
        };
        self.create(new.id, &new.text, new.filed, learned, None)
    }

    /// Takes over a memory of another app, or the newer text of one that was
    /// taken over before.
    pub fn import(&mut self, imported: Imported) -> Outcome {
        let drafted = self.update.memories.values().flatten();
        let saved = self.everything.memories.values();
        let found = known(drafted.chain(saved), imported.original);
        let found = found.map(|found| found.id);
        let found = found.and_then(|id| self.memory(id)).cloned();
        let replaced = match found {
            Some(mut found) if !is_replaced(&found, &imported.text, imported.updated) => {
                if found.forgotten.is_none() && is_newer(&found, imported.updated) {
                    found.imported_text_from = imported.updated;
                    self.put(found);
                }

                return Outcome::Known;
            }
            found => found.map(|found| found.id),
        };
        let (id, updated) = (replaced.unwrap_or(imported.id), imported.updated);
        let (done, outcome) = match replaced {
            Some(id) => (self.change_text(id, &imported.text), Outcome::Replaced),
            None => (self.take_over(imported), Outcome::Added),
        };
        if let Err(Problem(message)) = done {
            return Outcome::Refused { message };
        }

        if let Some(mut memory) = self.memory(id).cloned() {
            memory.imported_text_from = updated;
            self.put(memory);
        }

        outcome
    }

    /// Adds a memory that keeps when it was learned, and by whom.
    fn take_over(&mut self, imported: Imported) -> Result<(), Problem> {
        let original = Some(imported.original);
        let Imported {
            id,
            text,
            filed,
            learned,
            ..
        } = imported;
        self.create(id, &text, filed, learned, original)
    }

    /// Changes what differs between the two, unless somebody else has changed that
    /// since `before`.
    pub fn edit(&mut self, id: MemoryId, before: &Written, after: Written) -> Result<(), Problem> {
        let Some(memory) = self.memory(id) else {
            return Ok(());
        };
        let text = checked_text(&after.text)?;
        let filed = self.checked_filed(after.filed)?;
        let is_new_text = text != before.text && text != memory.text;
        let is_moved = filed != before.filed && filed != memory.filed;
        if (is_new_text && memory.text != before.text) || (is_moved && memory.filed != before.filed)
        {
            return Err(
                "This memory was changed in the meantime. Open it again to edit what it says now"
                    .into(),
            );
        }

        if is_new_text {
            self.change_text(id, &text)?;
        }

        if is_moved {
            self.file(id, filed)?;
        }

        Ok(())
    }

    /// What was found out about the old text does not hold for the new one.
    pub fn change_text(&mut self, id: MemoryId, text: &str) -> Result<(), Problem> {
        let text = checked_text(text)?;
        self.rewrite(id, text, |before| Changed::Text { before });
        Ok(())
    }

    pub fn file(&mut self, id: MemoryId, filed: Filed) -> Result<(), Problem> {
        let filed = self.checked_filed(filed)?;
        let Some(mut memory) = self.memory(id).cloned() else {
            return Ok(());
        };
        if memory.filed == filed {
            return Ok(());
        }

        if memory.filed.place != filed.place {
            self.settle(|ask| ask.memories().contains(&id));
        }

        let before = std::mem::replace(&mut memory.filed, filed);
        self.note(&mut memory, Changed::Filed { before });
        self.put(memory);
        Ok(())
    }

    pub fn check(&mut self, id: MemoryId, note: Option<String>) {
        if let Some(mut memory) = self.memory(id).cloned() {
            memory.checked = Some(Checked {
                at: self.now,
                by: self.by,
                note,
            });
            self.put(memory);
        }
    }

    pub fn forget(&mut self, id: MemoryId, reason: Option<String>) {
        let memory = self.memory(id).cloned();
        if let Some(mut memory) = memory.filter(|memory| memory.forgotten.is_none()) {
            memory.forgotten = Some(Forgotten {
                at: self.now,
                by: self.by,
                reason,
            });
            self.put(memory);
            self.settle(|ask| ask.memories().contains(&id));
        }
    }

    pub fn bring_back(&mut self, id: MemoryId) {
        let memory = self.memory(id).cloned();
        if let Some(mut memory) = memory.filter(|memory| memory.forgotten.is_some()) {
            memory.forgotten = None;
            self.note(&mut memory, Changed::BroughtBack);
            self.put(memory);
        }
    }

    /// Turns all of them into the one learned first, and returns that one.
    pub fn join(&mut self, ids: &[MemoryId], text: &str) -> Result<MemoryId, Problem> {
        let text = checked_text(text)?;
        let known = ids.iter().filter_map(|id| self.memory(*id));
        let first = known.min_by_key(|memory| (memory.learned.at, memory.id));
        let into = first.map(|memory| memory.id);
        let into = into.ok_or("Give the memories to join")?;
        let count = ids.len();
        self.rewrite(into, text, |before| Changed::Joined { count, before });
        for id in ids.iter().filter(|id| **id != into) {
            self.forget(*id, Some("It was joined with another memory".to_owned()));
        }

        Ok(into)
    }

    /// Lets every group know it.
    pub fn share(&mut self, id: MemoryId) -> Result<(), Problem> {
        let Some(memory) = self.memory(id) else {
            return Ok(());
        };
        let filed = Filed {
            place: Place::EveryGroup,
            ..memory.filed.clone()
        };
        self.file(id, filed)
    }

    pub fn keep_in_group(&mut self, id: MemoryId) {
        if let Some(mut memory) = self.memory(id).cloned() {
            self.note(&mut memory, Changed::KeptInGroup);
            self.put(memory);
        }
    }

    pub fn rename_subject(&mut self, place: Place, from: &str, to: &str) -> Result<(), Problem> {
        let to = checked_name(to, "Enter a name for the subject")?;
        let others = self.everything.memories.values();
        let others = others.filter(|memory| memory.filed.subject != from);
        let existing = spelling(others.map(|memory| &memory.filed), place, &to);
        let is_join = existing.is_some();
        let to = existing.unwrap_or(to);
        let moved = self.everything.memories.values();
        let moved = moved.filter(|memory| {
            memory.filed.place == place && memory.filed.subject == from && from != to
        });
        for memory in moved {
            let mut memory = memory.clone();
            let before = memory.filed.clone();
            memory.filed.subject.clone_from(&to);
            if is_join {
                self.note(&mut memory, Changed::Filed { before });
            }

            self.put(memory);
        }

        Ok(())
    }

    /// Counts that a chat uses it, at most once a day.
    pub fn use_in(&mut self, id: MemoryId, chat: ChatId) {
        const DAY_MS: u64 = 24 * 60 * 60 * 1000;
        const SHOWN_CHATS: usize = 20;
        let Some(mut memory) = self.memory(id).cloned() else {
            return;
        };
        let mut chats = memory.used.chats.iter();
        let is_counted =
            chats.any(|used| used.chat == chat && self.now.0.saturating_sub(used.at.0) < DAY_MS);
        if is_counted {
            return;
        }

        memory.used.times += 1;
        memory.used.chats.retain(|used| used.chat != chat);
        memory.used.chats.insert(0, UsedIn { chat, at: self.now });
        memory.used.chats.truncate(SHOWN_CHATS);
        self.put(memory);
    }

    /// Refuses to ask about memories of two groups, because whoever sees the
    /// question learns something of both.
    pub fn ask(&mut self, by: ChatId, ask: Ask) -> Result<(), Problem> {
        let memories = ask.memories().into_iter();
        let places = memories
            .filter_map(|id| self.memory(id))
            .map(|memory| memory.filed.place);
        let groups: BTreeSet<Place> = places.filter(|place| *place != Place::EveryGroup).collect();
        if groups.len() > 1 {
            return Err(
                "These two memories belong to different groups, so both can be true".into(),
            );
        }

        let question = Question {
            id: QuestionId::generate(),
            at: self.now,
            by,
            place: groups.first().copied().unwrap_or(Place::EveryGroup),
            ask,
        };
        self.update.questions.insert(question.id, Some(question));
        Ok(())
    }

    pub fn settle_question(&mut self, id: QuestionId) {
        self.update.questions.insert(id, None);
    }

    pub fn tidied(&mut self, by: ChatId, place: Place, what: Tidying, about: String) {
        let tidied = Tidied {
            id: TidiedId::generate(),
            at: self.now,
            by,
            place,
            what,
            about,
        };
        self.update.tidied.insert(tidied.id, Some(tidied));
    }

    fn create(
        &mut self,
        id: MemoryId,
        text: &str,
        filed: Filed,
        learned: Learned,
        imported: Option<MemoryId>,
    ) -> Result<(), Problem> {
        let memory = Memory {
            id,
            text: checked_text(text)?,
            filed: self.checked_filed(filed)?,
            learned,
            checked: None,
            used: Used::default(),
            changes: Vec::new(),
            forgotten: None,
            imported,
            imported_text_from: None,
        };
        self.put(memory);
        Ok(())
    }

    fn rewrite(&mut self, id: MemoryId, text: String, change: impl FnOnce(String) -> Changed) {
        let memory = self.memory(id).cloned();
        if let Some(mut memory) = memory.filter(|memory| memory.text != text) {
            let before = std::mem::replace(&mut memory.text, text);
            memory.checked = None;
            memory.imported_text_from = None;
            self.note(&mut memory, change(before));
            self.put(memory);
            self.settle(|ask| ask.memories().contains(&id));
        }
    }

    fn settle(&mut self, is_settled: impl Fn(&Ask) -> bool) {
        let questions = self.everything.questions.values();
        let settled = questions.filter(|question| is_settled(&question.ask));
        let settled = settled.map(|question| (question.id, None));
        self.update.questions.extend(settled);
    }

    /// Drops the oldest changes once a record would no longer fit the store.
    fn note(&self, memory: &mut Memory, what: Changed) {
        memory.changes.push(Change {
            at: self.now,
            by: self.by,
            what,
        });
        let mut room = LONGEST_HISTORY;
        let newest = memory.changes.iter().rev().take_while(|change| {
            let size = size(&change.what);
            let fits = size <= room;
            room = room.saturating_sub(size);
            fits
        });
        let kept = newest.count();
        memory.changes.drain(..memory.changes.len() - kept);
    }

    fn put(&mut self, memory: Memory) {
        self.update.memories.insert(memory.id, Some(memory));
    }

    /// Spells a subject and heading as they already are, if they exist.
    fn checked_filed(&self, filed: Filed) -> Result<Filed, Problem> {
        let subject = checked_name(&filed.subject, "Enter a subject")?;
        let heading = checked_name(&filed.heading, "Enter a heading")?;
        let known = || {
            let saved = self.everything.memories.values();
            let drafted = self.update.memories.values().flatten();
            saved.chain(drafted).map(|memory| &memory.filed)
        };
        let subject = spelling(known(), filed.place, &subject).unwrap_or(subject);
        let headings = known().filter(|known| {
            let is_there = known.place == filed.place && known.subject == subject;
            is_there && same(&known.heading, &heading)
        });
        let existing = headings.map(|known| known.heading.clone()).next();
        Ok(Filed {
            place: filed.place,
            subject,
            heading: existing.unwrap_or(heading),
        })
    }
}

/// About how many bytes the change takes.
fn size(changed: &Changed) -> usize {
    const REST: usize = 200;
    let text = match changed {
        Changed::Text { before } | Changed::Joined { before, .. } => before.len(),
        Changed::Filed { before } => before.subject.len() + before.heading.len(),
        Changed::KeptInGroup | Changed::BroughtBack => 0,
    };
    text + REST
}

fn spelling<'a>(
    mut known: impl Iterator<Item = &'a Filed>,
    place: Place,
    subject: &str,
) -> Option<String> {
    let known = known.find(|known| known.place == place && same(&known.subject, subject));
    known.map(|known| known.subject.clone())
}

/// The memory that was taken over from `original`, or that has that ID. One that
/// is not forgotten counts before one that is.
pub fn known<'a>(
    memories: impl Iterator<Item = &'a Memory>,
    original: MemoryId,
) -> Option<&'a Memory> {
    let known =
        memories.filter(|memory| memory.imported == Some(original) || memory.id == original);
    known.min_by_key(|memory| memory.forgotten.is_some())
}

/// Whether an import replaces the text of a memory that is known.
pub fn is_replaced(known: &Memory, text: &str, updated: Option<Timestamp>) -> bool {
    let is_other = checked_text(text).map_or(true, |text| text != known.text);
    known.forgotten.is_none() && is_newer(known, updated) && is_other
}

fn is_newer(known: &Memory, updated: Option<Timestamp>) -> bool {
    let text_from = known.imported_text_from.unwrap_or(known.text_from());
    updated.is_some_and(|updated| updated > text_from)
}

/// The subject and heading of a memory of another app.
pub fn imported_filed(place: Place, project: Option<&str>) -> Filed {
    let subject = project.and_then(|project| checked_name(project, "").ok());
    Filed {
        place,
        subject: subject.unwrap_or_else(|| NO_PROJECT.to_owned()),
        heading: IMPORTED_HEADING.to_owned(),
    }
}

pub fn same(one: &str, other: &str) -> bool {
    one.to_lowercase() == other.to_lowercase()
}

/// A text as it is saved, or why it cannot be a memory.
pub fn checked_text(text: &str) -> Result<String, Problem> {
    let is_shown = |character: &char| !character.is_control() || "\n\t".contains(*character);
    let text: String = text.chars().filter(is_shown).collect();
    let text = text.trim();
    if text.is_empty() {
        return Err("Enter what agents should know".into());
    }

    if text.chars().count() > LONGEST_TEXT {
        return Err(Problem(format!(
            "A memory must be {LONGEST_TEXT} characters or fewer"
        )));
    }

    Ok(text.to_owned())
}

/// A name or a remark on one line.
pub fn checked_name(name: &str, if_empty: &str) -> Result<String, Problem> {
    let name = one_line(name);
    if name.is_empty() {
        return Err(if_empty.into());
    }

    if name.chars().count() > LONGEST_NAME {
        return Err(Problem(format!(
            "A subject or heading must be {LONGEST_NAME} characters or fewer"
        )));
    }

    Ok(name)
}

pub fn one_line(text: &str) -> String {
    let visible = text.replace(|character: char| character.is_control(), " ");
    visible.split_whitespace().collect::<Vec<_>>().join(" ")
}
