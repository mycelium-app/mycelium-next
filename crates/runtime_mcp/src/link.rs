use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex, MutexGuard, OnceLock, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
};

use runtime_protocol::{
    app::ChannelId,
    id::AppId,
    mcp::{Answer, FromMcp, Question},
    raw::RawJson,
};
use tokio::sync::{OwnedSemaphorePermit, mpsc, oneshot};

/// The way to the server: sends messages, and matches answers to questions.
pub struct Link {
    out: mpsc::UnboundedSender<Outgoing>,
    /// `None` once no more answers can come.
    waiting: Mutex<Option<HashMap<u64, oneshot::Sender<Answer>>>>,
    next_id: AtomicU64,
    channels: Mutex<HashMap<ChannelId, OpenChannel>>,
    next_channel: AtomicU64,
}

/// A message on its way to the server.
pub struct Outgoing {
    pub message: FromMcp,
    /// Given back once the message is written.
    pub room: Option<OwnedSemaphorePermit>,
}

struct OpenChannel {
    messages: mpsc::UnboundedSender<RawJson>,
    closed_because: Arc<OnceLock<String>>,
}

impl Link {
    pub fn new(out: mpsc::UnboundedSender<Outgoing>) -> Self {
        Self {
            out,
            waiting: Mutex::new(Some(HashMap::new())),
            next_id: AtomicU64::new(1),
            channels: Mutex::default(),
            next_channel: AtomicU64::new(1),
        }
    }

    /// Messages are dropped once the server has gone, because the process is
    /// about to stop.
    pub fn send(&self, message: FromMcp) {
        let _ = self.out.send(Outgoing {
            message,
            room: None,
        });
    }

    /// [`Link::send`] for a message that takes up room until it is written.
    pub fn send_counted(&self, message: FromMcp, room: OwnedSemaphorePermit) {
        let _ = self.out.send(Outgoing {
            message,
            room: Some(room),
        });
    }

    /// Dropping the future withdraws the question.
    pub async fn ask(self: &Arc<Self>, question: Question) -> Answer {
        let (answer, mut asked) = self.ask_and_hold(question).await;
        asked.is_over = true;
        answer
    }

    /// Keeps what the answer gives until [`Asked`] is dropped.
    pub async fn ask_and_hold(self: &Arc<Self>, question: Question) -> (Answer, Asked) {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (sender, receiver) = oneshot::channel();
        match self.waiting().as_mut() {
            Some(waiting) => {
                waiting.insert(id, sender);
            }
            None => drop(sender),
        }

        let asked = Asked {
            link: Arc::clone(self),
            id,
            is_over: false,
        };
        self.send(FromMcp::Ask { id, question });
        let answer = receiver
            .await
            .unwrap_or_else(|_| Answer::Failed("Runtime stopped".to_owned()));
        (answer, asked)
    }

    pub fn answer(&self, id: u64, answer: Answer) {
        if let Some(sender) = self.forget(id) {
            let _ = sender.send(answer);
        }
    }

    pub fn open_channel(
        &self,
        app: AppId,
        closed_because: Arc<OnceLock<String>>,
    ) -> (ChannelId, mpsc::UnboundedReceiver<RawJson>) {
        let channel = ChannelId(self.next_channel.fetch_add(1, Ordering::Relaxed));
        let (messages, received) = mpsc::unbounded_channel();
        let open = OpenChannel {
            messages,
            closed_because,
        };
        self.channels().insert(channel, open);
        self.send(FromMcp::OpenApp { channel, app });
        (channel, received)
    }

    pub fn receive_from_app(&self, channel: ChannelId, message: RawJson) {
        if let Some(open) = self.channels().get(&channel) {
            let _ = open.messages.send(message);
        }
    }

    /// The other end closed it.
    pub fn channel_closed(&self, channel: ChannelId, reason: Option<String>) {
        if let (Some(open), Some(reason)) = (self.channels().remove(&channel), reason) {
            let _ = open.closed_because.set(reason);
        }
    }

    pub fn close_channel(&self, channel: ChannelId) {
        if self.channels().remove(&channel).is_some() {
            self.send(FromMcp::CloseApp { channel });
        }
    }

    fn channels(&self) -> MutexGuard<'_, HashMap<ChannelId, OpenChannel>> {
        self.channels.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Fails every open question, and every later one.
    pub fn close(&self) {
        *self.waiting() = None;
    }

    fn forget(&self, id: u64) -> Option<oneshot::Sender<Answer>> {
        self.waiting().as_mut()?.remove(&id)
    }

    fn waiting(&self) -> MutexGuard<'_, Option<HashMap<u64, oneshot::Sender<Answer>>>> {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A question that is withdrawn when this is dropped.
pub struct Asked {
    link: Arc<Link>,
    id: u64,
    is_over: bool,
}

impl Drop for Asked {
    fn drop(&mut self) {
        if self.is_over {
            return;
        }

        self.link.forget(self.id);
        self.link.send(FromMcp::Withdraw { id: self.id });
    }
}

#[cfg(test)]
mod tests {
    use runtime_protocol::mcp::ConnectionId;

    use super::*;

    #[tokio::test]
    async fn questions_fail_when_no_more_answers_can_come() {
        let (out, _messages) = mpsc::unbounded_channel();
        let link = Arc::new(Link::new(out));
        let question = || Question::CheckTools {
            connection: ConnectionId(1),
            tools: Vec::new(),
        };

        let (open, ()) = tokio::join!(link.ask(question()), async { link.close() });
        let later = link.ask(question()).await;

        assert!(matches!(open, Answer::Failed(_)));
        assert!(matches!(later, Answer::Failed(_)));
    }
}
