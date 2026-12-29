#![allow(clippy::unwrap_used, dead_code)]

use memory_protocol::{
    access::Level,
    draft::Problem,
    memory::{Filed, Memory, MemoryId, Place, Question},
    message::{Everything, Request, Update, Written},
    person,
};
use memory_server::{
    index::Index,
    tools::{self, Called, Groups, KnownGroup},
};
use runtime_client::app::{Caller, ToolError};
use runtime_protocol::{
    id::{ChatId, GroupId, Timestamp},
    raw::RawJson,
};
use serde_json::Value;

pub const DAY: u64 = 24 * 60 * 60 * 1000;

/// The store, with two groups that know nothing of each other.
pub struct World {
    pub everything: Everything,
    pub index: Index,
    pub groups: Groups,
    pub work: GroupId,
    pub home: GroupId,
    pub now: Timestamp,
}

impl World {
    pub fn new() -> Self {
        let (work, home) = (GroupId::generate(), GroupId::generate());
        let groups = [(work, "Work"), (home, "Home")].map(|(id, name)| {
            let name = name.to_owned();
            (
                id,
                KnownGroup {
                    name,
                    is_here: true,
                },
            )
        });
        Self {
            everything: Everything::default(),
            index: Index::default(),
            groups: groups.into(),
            work,
            home,
            now: Timestamp(1_798_000_000_000),
        }
    }

    pub fn person(&mut self, request: Request) -> Result<(), Problem> {
        let update = person::update(&self.everything, request, self.now)?;
        self.apply(update);
        Ok(())
    }

    pub fn apply(&mut self, update: Update) {
        for (id, memory) in &update.memories {
            self.index.remove(*id).unwrap();
            let kept = memory.iter().filter(|memory| memory.forgotten.is_none());
            for memory in kept {
                self.index.put(memory).unwrap();
            }
        }

        self.everything.apply(update);
    }

    /// The person writes down a memory about harbour.
    pub fn add(&mut self, place: Place, text: &str) -> MemoryId {
        self.now.0 += 1;
        let id = MemoryId::generate();
        let filed = filed(place, "harbour", "Testing");
        let text = text.to_owned();
        self.person(Request::Add { id, text, filed }).unwrap();
        id
    }

    pub fn edit(&self, id: MemoryId, text: &str, filed: Filed) -> Request {
        let memory = self.memory(id);
        let before = Written {
            text: memory.text.clone(),
            filed: memory.filed.clone(),
        };
        let text = text.to_owned();
        let after = Written { text, filed };
        Request::Edit { id, before, after }
    }

    pub fn set_access(&mut self, group: Option<GroupId>, place: Place, level: Level) {
        let request = Request::SetAccess {
            group,
            place,
            level,
        };
        self.person(request).unwrap();
    }

    pub fn call_as(
        &mut self,
        caller: &Caller,
        tool: &str,
        arguments: Value,
    ) -> Result<Called, ToolError> {
        let called = tools::call(
            &self.everything,
            &self.index,
            &self.groups,
            caller,
            tool,
            &RawJson::of(&arguments).unwrap(),
            self.now,
        )?;
        self.apply(called.update.clone());
        Ok(called)
    }

    pub fn call(&mut self, group: Option<GroupId>, tool: &str, arguments: Value) -> Called {
        self.call_as(&agent(group), tool, arguments).unwrap()
    }

    /// What an agent is told that was refused.
    pub fn refusal(&mut self, group: Option<GroupId>, tool: &str, arguments: Value) -> String {
        match self.call_as(&agent(group), tool, arguments) {
            Err(ToolError::Failed(message)) => message,
            other => panic!("{tool} was not refused: {other:?}"),
        }
    }

    /// How an agent says which text of a memory it read.
    pub fn version(&self, id: MemoryId) -> String {
        self.memory(id).text_from().0.to_string()
    }

    pub fn memory(&self, id: MemoryId) -> &Memory {
        &self.everything.memories[&id]
    }

    pub fn only_question(&self) -> Question {
        assert_eq!(self.everything.questions.len(), 1);
        self.everything.questions.values().next().unwrap().clone()
    }
}

pub fn agent(group: Option<GroupId>) -> Caller {
    Caller {
        group,
        chat: ChatId::generate(),
        agent: "Fix the upload".to_owned(),
        approved: false,
    }
}

pub fn filed(place: Place, subject: &str, heading: &str) -> Filed {
    Filed {
        place,
        subject: subject.to_owned(),
        heading: heading.to_owned(),
    }
}
