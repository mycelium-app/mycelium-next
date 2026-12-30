use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use runtime_client::Connection;
use runtime_protocol::{
    app::{self, ChannelId},
    command::Command,
    person::{
        FailedReason, FromWindow, LONGEST_PART, PARTS_AT_ONCE, Part, REQUESTS_AT_ONCE, RequestId,
        ToWindow,
    },
    raw::RawJson,
};
use serde::Deserialize;
use tokio::sync::{Semaphore, mpsc};

use crate::Changes;

/// No file of the service is larger.
pub(crate) const LARGEST: usize = 20 * 1024 * 1024;

/// What went wrong, for a person to read.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Problem {
    #[error("Mycelium Runtime closed the connection to Artefacts. Try again")]
    Closed,
    #[error("{message}")]
    Refused { code: String, message: String },
    /// The request ended early, and the service may have acted on it.
    #[error("{message}")]
    Failed { message: String },
    /// A change was sent, and nobody knows whether it was made.
    #[error("{message}")]
    Unsure { message: String },
    #[error("Mycelium Artefacts gave an answer that Workspaces cannot read")]
    NotArtefacts,
    #[error("This is too large to show")]
    TooLarge,
}

/// One open person channel. Clones share it.
#[derive(Clone)]
pub struct Line(Arc<Shared>);

struct Shared {
    connection: Connection,
    channel: ChannelId,
    places: Semaphore,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    is_closed: bool,
    last: u64,
    waiting: HashMap<RequestId, mpsc::UnboundedSender<ToWindow>>,
}

/// A request, or following, from its start to its end. Dropping it before its end
/// cancels it.
pub(crate) struct Exchange {
    line: Line,
    id: RequestId,
    answers: mpsc::UnboundedReceiver<ToWindow>,
}

#[derive(Deserialize)]
struct Refusal {
    code: String,
    message: String,
}

impl Line {
    pub fn new(connection: Connection, channel: ChannelId) -> Self {
        Self(Arc::new(Shared {
            connection,
            channel,
            places: Semaphore::new(REQUESTS_AT_ONCE),
            state: Mutex::default(),
        }))
    }

    /// Takes what arrived on the channel.
    pub fn hear(&self, message: ToWindow) {
        let (id, is_end) = match &message {
            ToWindow::Finished { id } | ToWindow::Failed { id, .. } => (*id, true),
            ToWindow::Answer { id, .. }
            | ToWindow::Body { id, .. }
            | ToWindow::Received { id }
            | ToWindow::Following { id }
            | ToWindow::Changed { id, .. } => (*id, false),
        };
        let mut state = self.state();
        if is_end {
            if let Some(waiting) = state.waiting.remove(&id) {
                let _ = waiting.send(message);
            }
        } else if let Some(waiting) = state.waiting.get(&id) {
            let _ = waiting.send(message);
        }
    }

    /// Ends every request on it, and every later one, with [`Problem::Closed`], or with
    /// [`Problem::Unsure`] for a change that was sent.
    /// Nothing is sent.
    pub fn close(&self) {
        let mut state = self.state();
        state.is_closed = true;
        state.waiting.clear();
        self.0.places.close();
    }

    /// `path` is added to the address of the service's web API.
    pub(crate) async fn ask(
        &self,
        method: &str,
        path: &str,
        content_type: Option<&str>,
        body: Vec<u8>,
    ) -> Result<(u16, Vec<u8>), Problem> {
        let place = self.0.places.acquire().await;
        let _place = place.map_err(|_| Problem::Closed)?;
        let length = u64::try_from(body.len()).unwrap_or(u64::MAX);
        let mut exchange = self.start(|id| FromWindow::Request {
            id,
            method: method.to_owned(),
            path: path.to_owned(),
            content_type: content_type.map(str::to_owned),
            length,
        })?;
        let id = exchange.id;
        let part_of = |bytes: &[u8]| FromWindow::Body {
            id,
            bytes: Part(bytes.to_vec()),
        };
        let mut parts = body.chunks(LONGEST_PART);
        for part in parts.by_ref().take(PARTS_AT_ONCE) {
            exchange.say(part_of(part));
        }

        let mut status = None;
        let mut answer = Vec::new();
        loop {
            let is_sent_change = method != "GET" && parts.len() == 0;
            let message = match exchange.next().await {
                Err(_) if is_sent_change => {
                    let message = "The connection to Artefacts was lost. Check whether this was \
                                   done before you try again";
                    return Err(Problem::Unsure {
                        message: message.to_owned(),
                    });
                }
                message => message?,
            };
            match message {
                ToWindow::Received { .. } => {
                    if status.is_none()
                        && let Some(part) = parts.next()
                    {
                        exchange.say(part_of(part));
                    }
                }
                ToWindow::Answer {
                    status: answered,
                    length,
                    ..
                } => {
                    if length.is_some_and(|length| length > LARGEST as u64) {
                        return Err(Problem::TooLarge);
                    }

                    status = Some(answered);
                }
                ToWindow::Body { bytes, .. } => exchange.keep(&mut answer, &bytes)?,
                ToWindow::Finished { .. } => {
                    let status = status.ok_or(Problem::NotArtefacts)?;
                    return Ok((status, answer));
                }
                ToWindow::Failed {
                    reason, message, ..
                } => {
                    let is_unsent =
                        matches!(reason, FailedReason::Refused | FailedReason::Cancelled);
                    return Err(if is_sent_change && !is_unsent {
                        Problem::Unsure { message }
                    } else {
                        Problem::Failed { message }
                    });
                }
                ToWindow::Following { .. } | ToWindow::Changed { .. } => {
                    return Err(Problem::NotArtefacts);
                }
            }
        }
    }

    pub(crate) fn follow(&self) -> Result<Changes, Problem> {
        let exchange = self.start(|id| FromWindow::Follow { id })?;
        Ok(Changes(exchange))
    }

    /// The order on the wire is the order of the IDs.
    fn start(&self, first: impl FnOnce(RequestId) -> FromWindow) -> Result<Exchange, Problem> {
        let (sender, answers) = mpsc::unbounded_channel();
        let mut state = self.state();
        if state.is_closed {
            return Err(Problem::Closed);
        }

        state.last += 1;
        let id = RequestId(state.last);
        state.waiting.insert(id, sender);
        self.send(&first(id));
        drop(state);

        Ok(Exchange {
            line: self.clone(),
            id,
            answers,
        })
    }

    fn send(&self, message: &FromWindow) {
        let message = RawJson::of(message).expect("a message is always valid JSON");
        let channel = self.0.channel;
        let send = Command::App(app::Command::Send { channel, message });
        drop(self.0.connection.request(send));
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Exchange {
    /// Sends nothing once it has ended or the line is closed.
    pub(crate) fn say(&self, message: FromWindow) {
        let state = self.line.state();
        if state.waiting.contains_key(&self.id) {
            self.line.send(&message);
        }
    }

    pub(crate) fn confirm(&self) {
        self.say(FromWindow::Received { id: self.id });
    }

    /// Adds a part of the answer, and confirms it.
    pub(crate) fn keep(&self, answer: &mut Vec<u8>, part: &Part) -> Result<(), Problem> {
        if answer.len() + part.0.len() > LARGEST {
            return Err(Problem::TooLarge);
        }

        answer.extend_from_slice(&part.0);
        self.confirm();
        Ok(())
    }

    pub(crate) async fn next(&mut self) -> Result<ToWindow, Problem> {
        let message = self.answers.recv().await;
        message.ok_or(Problem::Closed)
    }
}

impl Drop for Exchange {
    fn drop(&mut self) {
        let mut state = self.line.state();
        if state.waiting.remove(&self.id).is_some() {
            self.line.send(&FromWindow::Cancel { id: self.id });
        }
    }
}

/// What the service says with a status that is not 2xx.
pub(crate) fn refusal(body: &[u8]) -> Problem {
    let refusal = serde_json::from_slice::<Refusal>(body);
    refusal.map_or(Problem::NotArtefacts, |Refusal { code, message }| {
        Problem::Refused { code, message }
    })
}
