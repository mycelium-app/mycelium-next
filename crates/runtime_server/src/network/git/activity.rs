//! What chats did at Git servers and at OpenBao through this control plane node. No login and
//! no value is in it.

use std::{
    fs,
    os::unix::fs::OpenOptionsExt,
    path::Path,
    sync::{Arc, Mutex, PoisonError},
};

use runtime_protocol::{
    bao::{self, RecordedAction as RecordedBao},
    git::{Action, ActionFilter, GitRef, RecordedAction},
    id::{BaoToolId, ChatId, GitToolId, GroupId, MachineId, Timestamp},
    mcp::{CallPages, GroupFilter, MOST_CALLS_AT_ONCE, Outcome},
};
use rusqlite::{Connection, Row, ToSql, params, params_from_iter};
use serde::{Serialize, de::DeserializeOwned};

use crate::{blocking::blocking, clock::now};

/// Every action, saved before the server hears of it.
#[derive(Clone)]
pub struct Activity(Arc<Mutex<Connection>>);

#[derive(Debug, thiserror::Error)]
pub enum ActivityError {
    #[error(transparent)]
    Database(#[from] rusqlite::Error),
    #[error("cannot open the file: {0}")]
    File(#[from] std::io::Error),
    #[error("a record cannot be read: {0}")]
    Record(String),
}

/// An action that has no outcome yet.
#[derive(Clone, Debug)]
pub struct Begun {
    /// Requests of one session that do the same are one action.
    pub session: String,
    pub chat: ChatId,
    pub group: Option<GroupId>,
    pub worker: MachineId,
    pub tool: GitToolId,
    pub tool_name: String,
    pub action: Action,
    pub repository: String,
    pub refs: Vec<GitRef>,
    pub asked: bool,
}

/// An action at OpenBao that has no outcome yet.
#[derive(Clone, Debug)]
pub struct BegunBao {
    pub chat: ChatId,
    pub group: Option<GroupId>,
    pub worker: MachineId,
    pub tool: BaoToolId,
    pub tool_name: String,
    pub action: bao::Action,
    pub path: String,
    pub asked: bool,
}

/// No action of a Git tool gets an ID as high as this.
const FIRST_BAO: i64 = 1 << 52;

type Result<T> = std::result::Result<T, ActivityError>;

impl Activity {
    pub async fn open(path: &Path) -> Result<Self> {
        let path = path.to_owned();
        let opened = blocking(move || {
            let mut options = fs::OpenOptions::new();
            options.create(true).append(true).mode(0o600).open(&path)?;
            let database = Connection::open(path)?;
            database.execute_batch(
                "PRAGMA journal_mode = WAL;
                 PRAGMA synchronous = NORMAL;
                 CREATE TABLE IF NOT EXISTS actions (
                     id INTEGER PRIMARY KEY AUTOINCREMENT,
                     at INTEGER NOT NULL,
                     chat TEXT NOT NULL,
                     group_id TEXT,
                     worker TEXT NOT NULL,
                     tool TEXT NOT NULL,
                     tool_name TEXT NOT NULL,
                     action TEXT NOT NULL,
                     repository TEXT NOT NULL,
                     refs TEXT NOT NULL,
                     asked INTEGER NOT NULL,
                     outcome TEXT NOT NULL,
                     session TEXT NOT NULL,
                     kind TEXT NOT NULL,
                     UNIQUE (session, kind)
                 ) STRICT;
                 CREATE TABLE IF NOT EXISTS bao_actions (
                     id INTEGER PRIMARY KEY AUTOINCREMENT,
                     at INTEGER NOT NULL,
                     chat TEXT NOT NULL,
                     group_id TEXT,
                     worker TEXT NOT NULL,
                     tool TEXT NOT NULL,
                     tool_name TEXT NOT NULL,
                     action TEXT NOT NULL,
                     path TEXT NOT NULL,
                     asked INTEGER NOT NULL,
                     outcome TEXT NOT NULL
                 ) STRICT;",
            )?;
            database.execute(
                "INSERT INTO sqlite_sequence (name, seq) SELECT 'bao_actions', ?1
                 WHERE NOT EXISTS (SELECT 1 FROM sqlite_sequence WHERE name = 'bao_actions')",
                [FIRST_BAO],
            )?;
            Ok::<_, ActivityError>(database)
        });
        Ok(Self(Arc::new(Mutex::new(opened.await?))))
    }

    /// Records an action as unfinished, or goes on with that of an earlier request, and
    /// returns its ID.
    pub async fn begin(&self, action: Begun) -> Result<i64> {
        self.run(move |database| {
            let kind = match action.action {
                Action::Clone | Action::Fetch => "fetch",
                Action::Push => "push",
                Action::Delete => "delete",
            };
            let id = database.query_row(
                "INSERT INTO actions (at, chat, group_id, worker, tool, tool_name, action, repository, refs, asked, outcome, session, kind)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
                 ON CONFLICT (session, kind) DO UPDATE SET
                     action = excluded.action, refs = excluded.refs,
                     asked = max(asked, excluded.asked), outcome = excluded.outcome
                 RETURNING id",
                params![
                    i64::try_from(now().0).unwrap_or(i64::MAX),
                    action.chat.to_string(),
                    action.group.map(|group| group.to_string()),
                    action.worker.to_string(),
                    action.tool.to_string(),
                    action.tool_name,
                    to_text(&action.action)?,
                    action.repository,
                    to_text(&action.refs)?,
                    action.asked,
                    to_text(&Outcome::Unfinished)?,
                    action.session,
                    kind,
                ],
                |row| row.get(0),
            )?;
            Ok(id)
        })
        .await
    }

    /// The same at OpenBao, where each request is an action of its own.
    pub async fn begin_bao(&self, action: BegunBao) -> Result<i64> {
        self.run(move |database| {
            let id = database.query_row(
                "INSERT INTO bao_actions (at, chat, group_id, worker, tool, tool_name, action, path, asked, outcome)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                 RETURNING id",
                params![
                    i64::try_from(now().0).unwrap_or(i64::MAX),
                    action.chat.to_string(),
                    action.group.map(|group| group.to_string()),
                    action.worker.to_string(),
                    action.tool.to_string(),
                    action.tool_name,
                    to_text(&action.action)?,
                    action.path,
                    action.asked,
                    to_text(&Outcome::Unfinished)?,
                ],
                |row| row.get(0),
            )?;
            Ok(id)
        })
        .await
    }

    pub async fn finish(&self, action: i64, outcome: Outcome) -> Result<()> {
        self.finish_in("actions", action, outcome).await
    }

    pub async fn finish_bao(&self, action: i64, outcome: Outcome) -> Result<()> {
        self.finish_in("bao_actions", action, outcome).await
    }

    async fn finish_in(&self, table: &'static str, action: i64, outcome: Outcome) -> Result<()> {
        self.run(move |database| {
            database.execute(
                &format!("UPDATE {table} SET outcome = ?2 WHERE id = ?1"),
                params![action, to_text(&outcome)?],
            )?;
            Ok(())
        })
        .await
    }

    /// When a chat last used the server with the login.
    pub async fn last_used(&self, tool: GitToolId) -> Result<Option<Timestamp>> {
        self.last_used_in("actions", tool.to_string()).await
    }

    pub async fn last_used_bao(&self, tool: BaoToolId) -> Result<Option<Timestamp>> {
        self.last_used_in("bao_actions", tool.to_string()).await
    }

    async fn last_used_in(&self, table: &'static str, tool: String) -> Result<Option<Timestamp>> {
        self.run(move |database| {
            let newest: Option<i64> = database.query_row(
                &format!("SELECT MAX(at) FROM {table} WHERE tool = ?1 AND outcome = ?2"),
                params![tool, to_text(&Outcome::Succeeded)?],
                |row| row.get(0),
            )?;
            Ok(newest.map(|at| Timestamp(at.unsigned_abs())))
        })
        .await
    }

    /// Newest first, up to the limit of each kind. `node` is this machine.
    pub async fn list(
        &self,
        filter: ActionFilter,
        node: MachineId,
    ) -> Result<(Vec<RecordedAction>, Vec<RecordedBao>)> {
        self.run(move |database| {
            let mut conditions = Vec::new();
            let mut values: Vec<Box<dyn ToSql>> = Vec::new();
            let group = match filter.group {
                GroupFilter::Any => None,
                GroupFilter::NoGroup => {
                    conditions.push("group_id IS NULL".to_owned());
                    None
                }
                GroupFilter::Group(group) => Some(group.to_string()),
            };
            let equal = [
                ("group_id", group),
                ("worker", filter.worker.map(|it| it.to_string())),
                ("chat", filter.chat.map(|it| it.to_string())),
                ("tool", filter.tool.as_ref().map(ToString::to_string)),
            ];
            for (column, value) in equal {
                if let Some(value) = value {
                    values.push(Box::new(value));
                    conditions.push(format!("{column} = ?{}", values.len()));
                }
            }

            if let CallPages::Node { at, id } = filter.pages {
                let [at, id] = [at.0, id].map(|value| {
                    values.push(Box::new(i64::try_from(value).unwrap_or(i64::MAX)));
                    values.len()
                });
                conditions.push(format!("(at < ?{at} OR (at = ?{at} AND id < ?{id}))"));
            }

            let has_bao = filter.with_bao && filter.tool.is_none();
            let conditions = match conditions.is_empty() {
                true => String::new(),
                false => format!("WHERE {}", conditions.join(" AND ")),
            };
            let order = format!(
                "{conditions} ORDER BY at DESC, id DESC LIMIT {}",
                filter.limit.min(MOST_CALLS_AT_ONCE),
            );
            let query = format!(
                "SELECT id, at, chat, group_id, worker, tool, tool_name, action, repository, refs, asked, outcome
                 FROM actions {order}"
            );
            let mut statement = database.prepare(&query)?;
            let mut rows = statement.query(params_from_iter(&values))?;
            let mut actions = Vec::new();
            while let Some(row) = rows.next()? {
                actions.push(read_action(row, &node)?);
            }

            let mut bao_actions = Vec::new();
            if has_bao {
                let query = format!(
                    "SELECT id, at, chat, group_id, worker, tool, tool_name, action, path, asked, outcome
                     FROM bao_actions {order}"
                );
                let mut statement = database.prepare(&query)?;
                let mut rows = statement.query(params_from_iter(&values))?;
                while let Some(row) = rows.next()? {
                    bao_actions.push(read_bao_action(row, &node)?);
                }
            }

            Ok((actions, bao_actions))
        })
        .await
    }

    async fn run<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let database = self.0.clone();
        blocking(move || work(&database.lock().unwrap_or_else(PoisonError::into_inner))).await
    }
}

fn read_action(row: &Row<'_>, node: &MachineId) -> Result<RecordedAction> {
    let group: Option<String> = row.get(3)?;
    Ok(RecordedAction {
        id: row.get::<_, i64>(0)?.unsigned_abs(),
        at: Timestamp(row.get::<_, i64>(1)?.unsigned_abs()),
        chat: parse(&row.get::<_, String>(2)?)?,
        group: group.as_deref().map(parse::<GroupId>).transpose()?,
        worker: MachineId::new(row.get::<_, String>(4)?),
        tool: parse(&row.get::<_, String>(5)?)?,
        tool_name: row.get(6)?,
        action: from_text(&row.get::<_, String>(7)?)?,
        repository: row.get(8)?,
        refs: from_text(&row.get::<_, String>(9)?)?,
        asked: row.get(10)?,
        outcome: from_text(&row.get::<_, String>(11)?)?,
        node: node.clone(),
    })
}

fn read_bao_action(row: &Row<'_>, node: &MachineId) -> Result<RecordedBao> {
    let group: Option<String> = row.get(3)?;
    Ok(RecordedBao {
        id: row.get::<_, i64>(0)?.unsigned_abs(),
        at: Timestamp(row.get::<_, i64>(1)?.unsigned_abs()),
        chat: parse(&row.get::<_, String>(2)?)?,
        group: group.as_deref().map(parse::<GroupId>).transpose()?,
        worker: MachineId::new(row.get::<_, String>(4)?),
        tool: parse(&row.get::<_, String>(5)?)?,
        tool_name: row.get(6)?,
        action: from_text(&row.get::<_, String>(7)?)?,
        path: row.get(8)?,
        asked: row.get(9)?,
        outcome: from_text(&row.get::<_, String>(10)?)?,
        node: node.clone(),
    })
}

fn parse<T: std::str::FromStr<Err: std::fmt::Display>>(text: &str) -> Result<T> {
    text.parse()
        .map_err(|error: T::Err| ActivityError::Record(error.to_string()))
}

fn to_text(value: &impl Serialize) -> Result<String> {
    serde_json::to_string(value).map_err(|error| ActivityError::Record(error.to_string()))
}

fn from_text<T: DeserializeOwned>(text: &str) -> Result<T> {
    serde_json::from_str(text).map_err(|error| ActivityError::Record(error.to_string()))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn actions_are_kept_with_their_outcome_and_found_by_what_is_asked() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("git.db");
        let activity = Activity::open(&path).await.unwrap();
        let (tool, group) = (GitToolId::generate(), GroupId::generate());
        let atlas = MachineId::new("atlas");
        let push = |session: &str, group, asked| Begun {
            session: session.to_owned(),
            chat: ChatId::generate(),
            group,
            worker: MachineId::new("orion"),
            tool,
            tool_name: "git.example.com".to_owned(),
            action: Action::Push,
            repository: "sam/harvest".to_owned(),
            refs: vec![GitRef::Branch("main".to_owned())],
            asked,
        };
        let first = activity
            .begin(push("one", Some(group), true))
            .await
            .unwrap();
        assert_eq!(activity.last_used(tool).await.unwrap(), None);
        activity.finish(first, Outcome::Succeeded).await.unwrap();
        let second = activity.begin(push("two", None, false)).await.unwrap();
        let again = activity.begin(push("two", None, false)).await.unwrap();
        assert_eq!(again, second);
        drop(activity);

        let activity = Activity::open(&path).await.unwrap();
        assert!(activity.last_used(tool).await.unwrap().is_some());
        let every = ActionFilter {
            group: GroupFilter::Any,
            worker: None,
            chat: None,
            tool: Some(tool),
            limit: 10,
            pages: CallPages::Network(None),
            with_bao: false,
        };
        let (all, _) = activity.list(every.clone(), atlas.clone()).await.unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].outcome, Outcome::Unfinished);
        let [newest, oldest] = &all[..] else { panic!() };
        let older = ActionFilter {
            pages: CallPages::Node {
                at: newest.at,
                id: newest.id,
            },
            ..every.clone()
        };
        let (older, _) = activity.list(older, atlas.clone()).await.unwrap();
        assert_eq!(older, std::slice::from_ref(oldest));
        assert_eq!((oldest.asked, oldest.outcome), (true, Outcome::Succeeded));
        let of_no_group = ActionFilter {
            group: GroupFilter::NoGroup,
            ..every
        };
        let (of_no_group, _) = activity.list(of_no_group, atlas).await.unwrap();
        assert_eq!(of_no_group, std::slice::from_ref(newest));
    }
    #[tokio::test]
    async fn actions_at_openbao_are_listed_only_if_asked_for_and_have_ids_of_their_own() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("git.db");
        let tool = BaoToolId::generate();
        let begun = BegunBao {
            chat: ChatId::generate(),
            group: None,
            worker: MachineId::new("orion"),
            tool,
            tool_name: "Harvest".to_owned(),
            action: bao::Action::Write,
            path: "secret/data/harvest".to_owned(),
            asked: true,
        };
        for _ in 0..2 {
            let activity = Activity::open(&path).await.unwrap();
            let id = activity.begin_bao(begun.clone()).await.unwrap();
            activity.finish_bao(id, Outcome::Succeeded).await.unwrap();
        }

        let activity = Activity::open(&path).await.unwrap();
        assert!(activity.last_used_bao(tool).await.unwrap().is_some());
        let filter = |with_bao, tool| ActionFilter {
            group: GroupFilter::Any,
            worker: None,
            chat: None,
            tool,
            limit: 10,
            pages: CallPages::Network(None),
            with_bao,
        };
        let listed = async |with_bao, tool| {
            let listed = activity.list(filter(with_bao, tool), MachineId::new("atlas"));
            listed.await.unwrap().1
        };
        assert!(listed(false, None).await.is_empty());
        assert!(listed(true, Some(GitToolId::generate())).await.is_empty());
        let all = listed(true, None).await;
        let ids: Vec<_> = all.iter().map(|it| it.id).collect();
        let first = FIRST_BAO.unsigned_abs() + 1;
        assert_eq!(ids, [first + 1, first]);
        assert_eq!(all[0].path, "secret/data/harvest");
    }
}
