//! What the person does in the app. The server saves it, and the window shows it
//! before that.

use std::collections::BTreeSet;

use runtime_protocol::id::Timestamp;

use crate::{
    draft::{Draft, New, Problem},
    memory::{Ask, By, MemoryId, Question},
    message::{Answer, Everything, Request, Update},
};

/// What a request changes. A repeated one changes nothing more.
pub fn update(
    everything: &Everything,
    request: Request,
    now: Timestamp,
) -> Result<Update, Problem> {
    let mut draft = Draft::new(everything, now, By::Person);
    match request {
        Request::Add { id, text, filed } => {
            if draft.memory(id).is_none() {
                draft.add(New {
                    id,
                    text,
                    filed,
                    said_by_person: false,
                })?;
            }
        }
        Request::Import { memories } => {
            let known = everything.memories.values();
            let mut known: BTreeSet<MemoryId> = known.filter_map(|known| known.imported).collect();
            for memory in memories {
                if known.insert(memory.original) {
                    draft.take_over(memory)?;
                }
            }
        }
        Request::Edit { id, before, after } => {
            let memory = draft.memory(id);
            if memory.is_none_or(|memory| memory.forgotten.is_some()) {
                return Err(
                    "This memory was forgotten in the meantime. Bring it back in Forgotten to edit it"
                        .into(),
                );
            }

            draft.edit(id, &before, after)?;
        }
        Request::Forget { ids } => {
            for id in ids {
                draft.forget(id, None);
            }
        }
        Request::BringBack { id } => {
            if draft.memory(id).is_none() {
                return Err("This memory was already deleted for good".into());
            }

            draft.bring_back(id);
        }
        Request::RenameSubject { place, from, to } => draft.rename_subject(place, &from, &to)?,
        Request::Answer { question, answer } => {
            let question = everything.questions.get(&question);
            let question = question.ok_or(
                "This question was settled in the meantime. Check what the memory says now",
            )?;
            settle(&mut draft, question, answer)?;
        }
        Request::SetAccess {
            group,
            place,
            level,
        } => {
            let mut access = everything.access.clone();
            access.set(group, place, level);
            let access = (access != everything.access).then_some(access);
            return Ok(Update {
                access,
                ..Update::default()
            });
        }
    }

    Ok(draft.finish())
}

fn settle(draft: &mut Draft<'_>, question: &Question, answer: Answer) -> Result<(), Problem> {
    let memories: Vec<MemoryId> = question.ask.memories();
    match (&question.ask, answer) {
        (Ask::Disagree(_), Answer::Keep(kept)) if memories.contains(&kept) => {
            for id in memories.into_iter().filter(|id| *id != kept) {
                draft.forget(id, None);
            }

            draft.check(kept, None);
        }
        (Ask::Disagree(_) | Ask::NoLongerTrue { .. }, Answer::KeepAll) => {
            for id in memories {
                draft.check(id, None);
            }
        }
        (Ask::NoLongerTrue { memory, .. }, Answer::Forget) => draft.forget(*memory, None),
        (Ask::ForEveryGroup { memory }, Answer::Allow) => draft.share(*memory)?,
        (Ask::ForEveryGroup { memory }, Answer::Deny) => draft.keep_in_group(*memory),
        _ => return Err("This question has other answers. Open To check again".into()),
    }

    draft.settle_question(question.id);
    Ok(())
}
