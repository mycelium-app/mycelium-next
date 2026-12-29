use serde_json::Value;

use crate::version_1::Version1;

/// Updates of an ACP version 1 agent that another program kept.
#[derive(Default)]
pub struct StoredUpdates(Version1);

impl StoredUpdates {
    /// The update as version 2 has it, or `None` if version 2 has nothing like it.
    /// `place` is different for each update of the chat. It names a message to which
    /// the agent gave no ID.
    pub fn translate(&mut self, place: u64, mut update: Value) -> Option<Value> {
        self.0.translate_update(place, &mut update)?;

        Some(update)
    }
}
