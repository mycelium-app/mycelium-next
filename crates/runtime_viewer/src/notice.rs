//! What a machine that runs a chat asks the phone to show.

use runtime_mesh::Stream;
use runtime_protocol::{
    command::CommandError,
    id::MachineId,
    notifications::{Answered, NoticeQuestion},
};
use serde::Serialize;

pub struct NoticeArriving {
    pub from: MachineId,
    pub notice: NoticeQuestion,
    pub reply: NoticeReply,
}

pub struct NoticeReply(pub(crate) Stream);

impl NoticeReply {
    pub async fn when_used(self, milliseconds: Option<u64>) {
        self.answer(milliseconds).await;
    }

    pub async fn shown(self, answered: Answered) {
        self.answer(answered).await;
    }

    pub async fn done(self) {
        self.answer(()).await;
    }

    async fn answer(self, answer: impl Serialize) {
        if let Ok(answer) = serde_json::to_vec(&Ok::<_, CommandError>(answer)) {
            let _ = self.0.answer(&answer).await;
        }
    }
}
