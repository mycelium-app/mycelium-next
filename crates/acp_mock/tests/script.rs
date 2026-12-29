#![allow(clippy::unwrap_used)]

use std::{path::Path, str::FromStr, time::Duration};

use agent_client_protocol::{
    AcpAgent, Agent, Client, Error, Result, on_receive_notification, on_receive_request,
    schema::ProtocolVersion,
    v2::{ConnectionTo, Responder, schema},
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::sync::mpsc;

const PATIENCE: Duration = Duration::from_secs(20);

struct Session {
    connection: ConnectionTo<Agent>,
    updates: mpsc::UnboundedReceiver<schema::SessionUpdate>,
    folder: String,
}

/// Runs `test` as the client of a new `acp_mock` process that keeps its sessions in `folder`.
async fn with_agent<T>(
    folder: &Path,
    script: Value,
    test: impl AsyncFnOnce(Session) -> Result<T>,
) -> Result<T> {
    let script_file = folder.join("script.json");
    std::fs::write(&script_file, script.to_string()).map_err(Error::into_internal_error)?;
    let program = acp_mock::binary();
    let command = format!(
        "{} --script {} --sessions {}",
        program.display(),
        script_file.display(),
        folder.display()
    );
    let (sender, updates) = mpsc::unbounded_channel();
    let run = Client
        .v2()
        .on_receive_notification(
            async move |notification: schema::UpdateSessionNotification,
                        _connection: ConnectionTo<Agent>| {
                let _ = sender.send(notification.update);
                Ok(())
            },
            on_receive_notification!(),
        )
        .on_receive_request(
            async |request: schema::RequestPermissionRequest,
                   responder: Responder<schema::RequestPermissionResponse>,
                   _connection: ConnectionTo<Agent>| {
                let first = request.options[0].option_id.clone();
                responder.respond(schema::RequestPermissionResponse::new(
                    schema::RequestPermissionOutcome::Selected(
                        schema::SelectedPermissionOutcome::new(first),
                    ),
                ))
            },
            on_receive_request!(),
        )
        .on_receive_request(
            async |request: schema::CreateElicitationRequest,
                   responder: Responder<schema::CreateElicitationResponse>,
                   _connection: ConnectionTo<Agent>| {
                let action = match request.message.as_str() {
                    "Which branch?" => {
                        json!({ "action": "accept", "content": { "answer": "main" } })
                    }
                    _ => json!({ "action": "decline" }),
                };
                let response =
                    serde_json::from_value(action).map_err(Error::into_internal_error)?;
                responder.respond(response)
            },
            on_receive_request!(),
        )
        .connect_with(AcpAgent::from_str(&command)?, async move |connection| {
            let client = schema::Implementation::new("test", "0");
            connection
                .send_request(schema::InitializeRequest::new(ProtocolVersion::V2, client))
                .block_task()
                .await?;
            test(Session {
                connection,
                updates,
                folder: folder.display().to_string(),
            })
            .await
        });
    tokio::time::timeout(PATIENCE, run)
        .await
        .map_err(Error::into_internal_error)?
}

impl Session {
    async fn open(&self) -> Result<schema::SessionId> {
        let request = schema::NewSessionRequest::new(self.folder.as_str());
        let response = self.connection.send_request(request).block_task().await?;
        Ok(response.session_id)
    }

    async fn resume(&self, id: &schema::SessionId) -> Result<()> {
        let request = schema::ResumeSessionRequest::new(id.clone(), self.folder.as_str());
        self.connection.send_request(request).block_task().await?;
        Ok(())
    }

    async fn prompt(&self, id: &schema::SessionId, text: &str) -> Result<()> {
        let request = schema::PromptRequest::new(id.clone(), vec![text.into()]);
        self.connection.send_request(request).block_task().await?;
        Ok(())
    }

    fn cancel(&self, id: &schema::SessionId) -> Result<()> {
        self.connection
            .send_notification(schema::CancelSessionNotification::new(id.clone()))
    }

    async fn next(&mut self) -> Result<schema::SessionUpdate> {
        let update = self.updates.recv().await;
        update.ok_or_else(|| Error::internal_error().data("the agent is gone"))
    }

    /// The streamed text and stop reason of the current turn.
    async fn finish_turn(&mut self) -> Result<(String, schema::StopReason)> {
        let mut text = String::new();
        loop {
            match self.next().await? {
                schema::SessionUpdate::AgentMessageChunk(chunk) => {
                    if let schema::ContentBlock::Text(content) = chunk.content {
                        text.push_str(&content.text);
                    }
                }
                schema::SessionUpdate::StateUpdate(schema::StateUpdate::Idle(idle)) => {
                    if let Some(reason) = idle.stop_reason {
                        return Ok((text, reason));
                    }
                }
                _ => {}
            }
        }
    }

    async fn wait_until_running(&mut self) -> Result<()> {
        while !matches!(
            self.next().await?,
            schema::SessionUpdate::StateUpdate(schema::StateUpdate::Running(_))
        ) {}
        Ok(())
    }
}

#[tokio::test]
async fn echoes_a_prompt_without_a_script() {
    let folder = TempDir::new().unwrap();
    let turn = with_agent(folder.path(), json!({}), async |mut session| {
        let id = session.open().await?;
        session.prompt(&id, "hello there").await?;
        session.finish_turn().await
    });

    let (text, reason) = turn.await.unwrap();

    assert_eq!(text, "Echo: hello there");
    assert_eq!(reason, schema::StopReason::EndTurn);
}

#[tokio::test]
async fn says_which_permission_was_given() {
    let folder = TempDir::new().unwrap();
    let script = json!({ "turns": [[{ "ask": { "title": "Run the tests" } }]] });
    let turn = with_agent(folder.path(), script, async |mut session| {
        let id = session.open().await?;
        session.prompt(&id, "go").await?;
        session.finish_turn().await
    });

    let (text, _) = turn.await.unwrap();

    assert_eq!(text, "Chosen: allow");
}

#[tokio::test]
async fn says_what_a_person_answered() {
    let folder = TempDir::new().unwrap();
    let script = json!({ "turns": [[
        { "question": { "message": "Which branch?" } },
        { "question": { "message": "Which colour?" } },
    ]] });
    let turn = with_agent(folder.path(), script, async |mut session| {
        let id = session.open().await?;
        session.prompt(&id, "go").await?;
        session.finish_turn().await
    });

    let (text, _) = turn.await.unwrap();

    assert_eq!(text, "Answered: mainNot answered");
}

#[tokio::test]
async fn reports_a_usage_limit_as_a_quota_error() {
    let folder = TempDir::new().unwrap();
    let script = json!({ "turns": [["usage_limit"]] });
    let turn = with_agent(folder.path(), script, async |mut session| {
        let id = session.open().await?;
        session.prompt(&id, "go").await?;
        session.finish_turn().await
    });

    let (_, reason) = turn.await.unwrap();

    let schema::StopReason::Error(stop) = reason else {
        panic!("expected an error, got {reason:?}");
    };
    assert_eq!(stop.error.unwrap().code, schema::ErrorCode::QuotaExceeded);
}

#[tokio::test]
async fn a_cancel_ends_a_hanging_turn() {
    let folder = TempDir::new().unwrap();
    let script = json!({ "turns": [[{ "hang": {} }]] });
    let turn = with_agent(folder.path(), script, async |mut session| {
        let id = session.open().await?;
        session.prompt(&id, "go").await?;
        session.wait_until_running().await?;
        session.cancel(&id)?;
        session.finish_turn().await
    });

    let (_, reason) = turn.await.unwrap();

    assert_eq!(reason, schema::StopReason::Cancelled);
}

#[tokio::test]
async fn can_ignore_a_cancel() {
    let folder = TempDir::new().unwrap();
    let script = json!({ "turns": [[{ "hang": { "ignore_cancel": true } }]] });
    let still_running = with_agent(folder.path(), script, async |mut session| {
        let id = session.open().await?;
        session.prompt(&id, "go").await?;
        session.wait_until_running().await?;
        session.cancel(&id)?;
        let turn = tokio::time::timeout(Duration::from_millis(200), session.finish_turn()).await;
        Ok(turn.is_err())
    });

    assert!(still_running.await.unwrap());
}

#[tokio::test]
async fn another_process_resumes_a_session_after_a_crash() {
    let folder = TempDir::new().unwrap();
    let script = json!({ "turns": [
        [{ "say": { "text": "half an " } }, { "crash": { "code": 3 } }],
        [{ "say": { "text": "second turn" } }],
    ] });
    let mut crashed_session = None;
    let crash = with_agent(folder.path(), script.clone(), async |mut session| {
        let id = session.open().await?;
        crashed_session = Some(id.clone());
        session.prompt(&id, "go").await?;
        session.finish_turn().await
    });
    assert!(crash.await.is_err());
    let id = crashed_session.unwrap();

    let turn = with_agent(folder.path(), script, async |mut session| {
        session.resume(&id).await?;
        session.prompt(&id, "again").await?;
        session.finish_turn().await
    });

    let (text, _) = turn.await.unwrap();
    assert_eq!(text, "second turn");
}

#[tokio::test]
async fn can_forget_its_sessions() {
    let folder = TempDir::new().unwrap();
    let script = json!({ "forgets_sessions": true });
    let resumed = with_agent(folder.path(), script, async |session| {
        let id = session.open().await?;
        Ok(session.resume(&id).await.is_ok())
    });

    assert!(!resumed.await.unwrap());
}

#[tokio::test]
async fn a_repeated_prompt_runs_once() {
    let folder = TempDir::new().unwrap();
    let outcome = with_agent(folder.path(), json!({}), async |mut session| {
        let id = session.open().await?;
        let request = schema::PromptRequest::new(id.clone(), vec!["once".into()])
            .idempotency_key(schema::IdempotencyKey::generate());
        let first = session.connection.send_request(request.clone());
        let second = session.connection.send_request(request);
        let first = first.block_task().await?;
        let second = second.block_task().await?;
        session.finish_turn().await?;
        session.prompt(&id, "next").await?;
        let (next_text, _) = session.finish_turn().await?;
        Ok((first.message_id == second.message_id, next_text))
    });

    assert_eq!(outcome.await.unwrap(), (true, "Echo: next".to_owned()));
}
