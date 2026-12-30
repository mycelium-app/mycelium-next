use runtime_protocol::person::ToWindow;
use serde::Deserialize;

use crate::{
    Problem,
    line::{Exchange, refusal},
};

const TOLD: [&str; 9] = [
    "artefact",
    "page",
    "collection",
    "comments",
    "access",
    "groups",
    "connections",
    "requests",
    "stars",
];

/// Says when something changed. What was missed while it was not followed is not
/// repeated.
pub struct Changes(pub(crate) Exchange);

#[derive(Deserialize)]
struct Change {
    #[serde(rename = "type")]
    kind: String,
}

impl Changes {
    /// Returns once the service is followed, when the current state has to be read,
    /// and then when something that this client can read has changed. After an error
    /// it has to be followed again.
    pub async fn next(&mut self) -> Result<(), Problem> {
        let mut refused = Vec::new();
        loop {
            match self.0.next().await? {
                ToWindow::Following { .. } => return Ok(()),
                ToWindow::Changed { text, .. } => {
                    self.0.confirm();
                    let change: Option<Change> = serde_json::from_str(&text).ok();
                    if change.is_some_and(|change| TOLD.contains(&change.kind.as_str())) {
                        return Ok(());
                    }
                }
                ToWindow::Body { bytes, .. } => self.0.keep(&mut refused, &bytes)?,
                ToWindow::Finished { .. } => return Err(refusal(&refused)),
                ToWindow::Failed { message, .. } => return Err(Problem::Failed { message }),
                ToWindow::Answer { .. } | ToWindow::Received { .. } => {}
            }
        }
    }
}
