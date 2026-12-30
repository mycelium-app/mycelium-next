use std::{
    path::Path,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use runtime_protocol::{
    id::{ChatId, GroupId, MachineId, McpServerId, Timestamp},
    mcp::{
        CallFilter, CallPages, ChatOpened, GroupFilter, MOST_CALLS_AT_ONCE, Outcome, RecordedCall,
        ToolId,
    },
};
use rusqlite::{Connection, Row, ToSql, params, params_from_iter};
use serde::{Serialize, de::DeserializeOwned};

/// Every call, saved before its tool runs.
#[derive(Clone)]
pub struct Audit {
    database: Arc<Mutex<Connection>>,
}

#[derive(Debug, thiserror::Error)]
pub enum AuditError {
    #[error(transparent)]
    Database(#[from] rusqlite::Error),
    #[error("cannot open the file: {0}")]
    File(#[from] std::io::Error),
    #[error("a record cannot be read: {0}")]
    Record(String),
    #[error("the task that writes records stopped")]
    Stopped,
}

impl Audit {
    pub fn open(path: &Path) -> Result<Self, AuditError> {
        let mut options = std::fs::OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        options.open(path)?;

        let database = Connection::open(path)?;
        database.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             CREATE TABLE IF NOT EXISTS calls (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 at INTEGER NOT NULL,
                 chat TEXT NOT NULL,
                 group_id TEXT,
                 worker TEXT NOT NULL,
                 server TEXT NOT NULL,
                 server_name TEXT NOT NULL,
                 tool TEXT NOT NULL,
                 asked INTEGER NOT NULL,
                 outcome TEXT NOT NULL,
                 took_ms INTEGER
             ) STRICT;",
        )?;
        Ok(Self {
            database: Arc::new(Mutex::new(database)),
        })
    }

    /// Records a call as unfinished, and returns its ID.
    pub async fn begin(
        &self,
        chat: &ChatOpened,
        tool: &ToolId,
        server_name: &str,
    ) -> Result<i64, AuditError> {
        let chat = chat.clone();
        let tool = tool.clone();
        let server_name = server_name.to_owned();
        self.run(move |database| {
            database.execute(
                "INSERT INTO calls (at, chat, group_id, worker, server, server_name, tool, asked, outcome)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, ?8)",
                params![
                    now(),
                    chat.chat.to_string(),
                    chat.group.map(|group| group.to_string()),
                    chat.worker.to_string(),
                    tool.server.to_string(),
                    server_name,
                    tool.tool,
                    to_text(&Outcome::Unfinished)?,
                ],
            )?;
            Ok(database.last_insert_rowid())
        })
        .await
    }

    pub async fn finish(
        &self,
        call: i64,
        asked: bool,
        outcome: Outcome,
        took: Option<Duration>,
    ) -> Result<(), AuditError> {
        let took_ms = took.map(|took| i64::try_from(took.as_millis()).unwrap_or(i64::MAX));
        self.run(move |database| {
            database.execute(
                "UPDATE calls SET asked = ?2, outcome = ?3, took_ms = ?4 WHERE id = ?1",
                params![call, asked, to_text(&outcome)?, took_ms],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn list(&self, filter: CallFilter) -> Result<Vec<RecordedCall>, AuditError> {
        self.run(move |database| {
            let mut conditions = vec!["1 = 1".to_owned()];
            let mut values: Vec<Box<dyn ToSql>> = Vec::new();
            let mut must_equal = |column: &str, value: String| {
                values.push(Box::new(value));
                conditions.push(format!("{column} = ?{}", values.len()));
            };
            if let GroupFilter::Group(group) = filter.group {
                must_equal("group_id", group.to_string());
            }

            if let Some(worker) = filter.worker {
                must_equal("worker", worker.to_string());
            }

            if let Some(chat) = filter.chat {
                must_equal("chat", chat.to_string());
            }

            if let Some(server) = filter.server {
                must_equal("server", server.to_string());
            }

            if filter.group == GroupFilter::NoGroup {
                conditions.push("group_id IS NULL".to_owned());
            }

            let mut bind = |value: u64| {
                values.push(Box::new(i64::try_from(value).unwrap_or(i64::MAX)));
                values.len()
            };
            match filter.pages {
                None => {
                    if let Some(before) = filter.before {
                        conditions.push(format!("id < ?{}", bind(before)));
                    }
                }
                Some(CallPages::Node { at, id }) => {
                    let (at, id) = (bind(at.0), bind(id));
                    conditions.push(format!("(at < ?{at} OR (at = ?{at} AND id < ?{id}))"));
                }
                Some(CallPages::Network(_)) => {}
            }

            let order = match filter.pages {
                Some(_) => "at DESC, id DESC",
                None => "id DESC",
            };

            let query = format!(
                "SELECT id, at, chat, group_id, worker, server, server_name, tool, asked, outcome, took_ms
                 FROM calls WHERE {} ORDER BY {order} LIMIT {}",
                conditions.join(" AND "),
                filter.limit.min(MOST_CALLS_AT_ONCE),
            );
            let mut statement = database.prepare(&query)?;
            let mut rows = statement.query(params_from_iter(values))?;
            let mut calls = Vec::new();
            while let Some(row) = rows.next()? {
                calls.push(read_call(row)?);
            }

            Ok(calls)
        })
        .await
    }

    async fn run<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Connection) -> Result<T, AuditError> + Send + 'static,
    ) -> Result<T, AuditError> {
        let database = Arc::clone(&self.database);
        let task = tokio::task::spawn_blocking(move || {
            work(&database.lock().unwrap_or_else(PoisonError::into_inner))
        });
        task.await.map_err(|_| AuditError::Stopped)?
    }
}

fn read_call(row: &Row<'_>) -> Result<RecordedCall, AuditError> {
    let chat: String = row.get(2)?;
    let group: Option<String> = row.get(3)?;
    let server: String = row.get(5)?;
    let outcome: String = row.get(9)?;
    let took_ms: Option<i64> = row.get(10)?;
    Ok(RecordedCall {
        id: row.get::<_, i64>(0)?.unsigned_abs(),
        at: Timestamp(row.get::<_, i64>(1)?.unsigned_abs()),
        chat: parse::<ChatId>(&chat)?,
        group: group.as_deref().map(parse::<GroupId>).transpose()?,
        worker: MachineId::new(row.get::<_, String>(4)?),
        tool: ToolId {
            server: parse::<McpServerId>(&server)?,
            tool: row.get(7)?,
        },
        server_name: row.get(6)?,
        asked: row.get(8)?,
        outcome: from_text(&outcome)?,
        took_ms: took_ms.map(i64::unsigned_abs),
        node: None,
    })
}

fn parse<T: std::str::FromStr<Err: std::fmt::Display>>(text: &str) -> Result<T, AuditError> {
    text.parse()
        .map_err(|error: T::Err| AuditError::Record(error.to_string()))
}

fn to_text(value: &impl Serialize) -> Result<String, AuditError> {
    let value =
        serde_json::to_value(value).map_err(|error| AuditError::Record(error.to_string()))?;
    let text = value.as_str().unwrap_or_default();
    Ok(text.to_owned())
}

fn from_text<T: DeserializeOwned>(text: &str) -> Result<T, AuditError> {
    serde_json::from_value(text.into()).map_err(|error| AuditError::Record(error.to_string()))
}

fn now() -> i64 {
    let since_1970 = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    i64::try_from(since_1970.as_millis()).unwrap_or(i64::MAX)
}
