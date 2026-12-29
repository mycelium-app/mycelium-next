use runtime_protocol::id::ChatId;
use tokio::sync::broadcast::{self, Receiver, Sender};

const REMEMBERED: usize = 256;

/// Tells list followers which chats were created, changed or deleted.
#[derive(Clone)]
pub struct Changes(Sender<ChatId>);

impl Changes {
    pub fn new() -> Self {
        Self(broadcast::channel(REMEMBERED).0)
    }

    pub fn publish(&self, chat: ChatId) {
        let _ = self.0.send(chat);
    }

    pub fn follow(&self) -> Receiver<ChatId> {
        self.0.subscribe()
    }
}
