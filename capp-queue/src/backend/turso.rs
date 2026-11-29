//! Turso-backed task queue (feature `turso`).
//!
//! Tasks live in one SQL table, `{prefix}tasks`, created on first open:
//!
//! | column        | meaning                                                  |
//! |---------------|----------------------------------------------------------|
//! | `id`          | task uuid (v7, text) — primary key                        |
//! | `task`        | serialized `Task<D>`; JSON text with [`JsonSerializer`]  |
//! | `state`       | `queued`, `in_flight`, `done` or `failed`                |
//! | `attempts`    | `task.retries` at the last push/nack                     |
//! | `tag`         | round-robin tag (`NULL` for the FIFO queue)              |
//! | `queued_at`   | unix ms, from `task.queued_at`                           |
//! | `started_at`  | unix ms of the last pop                                  |
//! | `finished_at` | unix ms of ack/nack                                      |
//! | `updated_at`  | unix ms of the last write                                |
//!
//! Index: `(state, tag, queued_at)`. Because the table is plain SQL you can
//! inspect it directly, e.g. queue depth per state and tag:
//!
//! ```sql
//! SELECT state, tag, count(*) FROM capp_tasks GROUP BY state, tag;
//! ```
//!
//! Semantics match the other backends: `push` of an existing id requeues it
//! (the retry path), `pop` atomically moves the oldest queued row to
//! `in_flight`, `ack` deletes it (or marks it `done` for
//! [`TursoQueueConfig::done_retention`]), and `nack` marks it `failed`
//! (terminal, the equivalent of a dead-letter queue).
//!
//! # Concurrency and sharing
//!
//! The queue uses one connection behind an async mutex, so operations from one
//! process are serialized. It can share a database file with the application's
//! own tables ([`TursoTaskQueue::from_database`]); use
//! [`TursoQueueConfig::table_prefix`] to keep several queues in one file.
//!
//! Opening the same file from **several processes** relies on Turso's
//! experimental multi-process WAL coordination. That is not covered by this
//! crate's tests; don't rely on it.
//!
//! [`JsonSerializer`]: crate::JsonSerializer

use std::{fmt, marker::PhantomData, path::Path, time::Duration};

use async_trait::async_trait;
use serde::{Serialize, de::DeserializeOwned};
use tokio::sync::Mutex;
use turso::{
    Builder, Connection, Database, Value, transaction::TransactionBehavior,
};

use super::sql_common::{
    DEFAULT_TABLE_PREFIX, STATE_DONE, STATE_FAILED, STATE_IN_FLIGHT, STATE_QUEUED,
    now_millis, retention_cutoff, unix_millis, validate_prefix,
};
use crate::{Task, TaskId, TaskQueue, TaskQueueError, TaskSerializer};

/// Configuration shared by [`TursoTaskQueue`] and
/// [`TursoRoundRobinTaskQueue`](super::TursoRoundRobinTaskQueue).
#[derive(Debug, Clone)]
pub struct TursoQueueConfig {
    /// Prefix for the table name (`{prefix}tasks`). ASCII letters, digits and
    /// underscores only. Default: `capp_`.
    pub table_prefix: String,
    /// `None` (default): `ack` deletes the row. `Some(d)`: `ack` marks the
    /// row `done` and rows finished more than `d` ago are purged on later
    /// acks.
    pub done_retention: Option<Duration>,
    /// Switch the database to MVCC (`PRAGMA journal_mode = 'mvcc'`) and use
    /// `BEGIN CONCURRENT` transactions. Default `false`: `BEGIN IMMEDIATE`
    /// in WAL mode. MVCC keeps its log outside the WAL, so WAL-shipping
    /// backup tools (e.g. Litestream) may not capture it.
    pub use_mvcc: bool,
}

impl Default for TursoQueueConfig {
    fn default() -> Self {
        Self {
            table_prefix: DEFAULT_TABLE_PREFIX.to_string(),
            done_retention: None,
            use_mvcc: false,
        }
    }
}

/// SQL storage shared by the FIFO and round-robin Turso queues.
pub(crate) struct TursoStore {
    _db: Database,
    conn: Mutex<Connection>,
    table: String,
    done_retention: Option<Duration>,
    behavior: TransactionBehavior,
}

impl TursoStore {
    pub(crate) async fn open(
        db: Database,
        config: &TursoQueueConfig,
    ) -> Result<Self, TaskQueueError> {
        validate_prefix(&config.table_prefix)?;
        let conn = db.connect()?;
        let behavior = if config.use_mvcc {
            conn.pragma_update("journal_mode", "'mvcc'").await?;
            TransactionBehavior::Concurrent
        } else {
            TransactionBehavior::Immediate
        };

        let table = format!("{}tasks", config.table_prefix);
        conn.execute_batch(format!(
            "CREATE TABLE IF NOT EXISTS {table} (
                id TEXT PRIMARY KEY NOT NULL,
                task BLOB NOT NULL,
                state TEXT NOT NULL,
                attempts INTEGER NOT NULL DEFAULT 0,
                tag TEXT,
                queued_at INTEGER NOT NULL,
                started_at INTEGER,
                finished_at INTEGER,
                updated_at INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS {table}_state_tag_queued
                ON {table} (state, tag, queued_at);"
        ))
        .await?;

        Ok(Self {
            _db: db,
            conn: Mutex::new(conn),
            table,
            done_retention: config.done_retention,
            behavior,
        })
    }

    /// Insert a task as `queued`, or requeue an existing one (retry path).
    pub(crate) async fn push(
        &self,
        id: &TaskId,
        tag: Option<String>,
        task: Vec<u8>,
        attempts: u32,
        queued_at: i64,
    ) -> Result<(), TaskQueueError> {
        let conn = self.conn.lock().await;
        let t = &self.table;
        conn.execute(
            format!(
                "INSERT INTO {t}
                    (id, task, state, attempts, tag, queued_at, updated_at)
                 VALUES (?1, ?2, '{STATE_QUEUED}', ?3, ?4, ?5, ?6)
                 ON CONFLICT(id) DO UPDATE SET
                    task = excluded.task,
                    state = '{STATE_QUEUED}',
                    attempts = excluded.attempts,
                    tag = excluded.tag,
                    started_at = NULL,
                    finished_at = NULL,
                    updated_at = excluded.updated_at"
            ),
            vec![
                id_value(id),
                bytes_value(task),
                Value::Integer(attempts.into()),
                tag.map_or(Value::Null, Value::Text),
                Value::Integer(queued_at),
                Value::Integer(now_millis()),
            ],
        )
        .await?;
        Ok(())
    }

    /// Atomically claim the oldest queued task (optionally within one tag)
    /// and return its serialized bytes.
    pub(crate) async fn claim(
        &self,
        tag: Option<&str>,
    ) -> Result<Option<Vec<u8>>, TaskQueueError> {
        let mut conn = self.conn.lock().await;
        let tx = conn.transaction_with_behavior(self.behavior).await?;
        let t = &self.table;

        let (filter, params) = match tag {
            Some(tag) => ("AND tag = ?1", vec![Value::Text(tag.to_string())]),
            None => ("", vec![]),
        };
        let mut rows = tx
            .query(
                format!(
                    "SELECT id, task FROM {t}
                     WHERE state = '{STATE_QUEUED}' {filter}
                     ORDER BY queued_at, id LIMIT 1"
                ),
                params,
            )
            .await?;
        let Some(row) = rows.next().await? else {
            drop(rows);
            tx.commit().await?;
            return Ok(None);
        };
        let id = row.get_value(0)?;
        let task = value_bytes(row.get_value(1)?)?;
        drop(rows);

        let changed = tx
            .execute(
                format!(
                    "UPDATE {t} SET state = '{STATE_IN_FLIGHT}',
                        started_at = ?2, updated_at = ?2
                     WHERE id = ?1 AND state = '{STATE_QUEUED}'"
                ),
                vec![id, Value::Integer(now_millis())],
            )
            .await?;
        tx.commit().await?;

        if changed == 1 {
            Ok(Some(task))
        } else {
            Err(TaskQueueError::QueueError(
                "task was claimed concurrently".into(),
            ))
        }
    }

    pub(crate) async fn ack(&self, id: &TaskId) -> Result<(), TaskQueueError> {
        let mut conn = self.conn.lock().await;
        let t = &self.table;
        match self.done_retention {
            None => {
                conn.execute(
                    format!("DELETE FROM {t} WHERE id = ?1"),
                    vec![id_value(id)],
                )
                .await?;
            }
            Some(retention) => {
                let tx = conn.transaction_with_behavior(self.behavior).await?;
                let now = now_millis();
                tx.execute(
                    format!(
                        "UPDATE {t} SET state = '{STATE_DONE}',
                            finished_at = ?2, updated_at = ?2
                         WHERE id = ?1"
                    ),
                    vec![id_value(id), Value::Integer(now)],
                )
                .await?;
                tx.execute(
                    format!(
                        "DELETE FROM {t}
                         WHERE state = '{STATE_DONE}' AND finished_at < ?1"
                    ),
                    vec![Value::Integer(retention_cutoff(retention))],
                )
                .await?;
                tx.commit().await?;
            }
        }
        Ok(())
    }

    /// Mark a task `failed` (terminal), storing its final state.
    pub(crate) async fn nack(
        &self,
        id: &TaskId,
        task: Vec<u8>,
        attempts: u32,
    ) -> Result<(), TaskQueueError> {
        let conn = self.conn.lock().await;
        let t = &self.table;
        let now = now_millis();
        conn.execute(
            format!(
                "UPDATE {t} SET state = '{STATE_FAILED}', task = ?2,
                    attempts = ?3, finished_at = ?4, updated_at = ?4
                 WHERE id = ?1"
            ),
            vec![
                id_value(id),
                bytes_value(task),
                Value::Integer(attempts.into()),
                Value::Integer(now),
            ],
        )
        .await?;
        Ok(())
    }

    /// Update the stored task without changing its state.
    pub(crate) async fn set(
        &self,
        id: &TaskId,
        task: Vec<u8>,
    ) -> Result<(), TaskQueueError> {
        let conn = self.conn.lock().await;
        let t = &self.table;
        conn.execute(
            format!("UPDATE {t} SET task = ?2, updated_at = ?3 WHERE id = ?1"),
            vec![
                id_value(id),
                bytes_value(task),
                Value::Integer(now_millis()),
            ],
        )
        .await?;
        Ok(())
    }

    /// Move every `in_flight` row back to `queued`.
    pub(crate) async fn recover(&self) -> Result<u64, TaskQueueError> {
        let conn = self.conn.lock().await;
        let t = &self.table;
        let n = conn
            .execute(
                format!(
                    "UPDATE {t} SET state = '{STATE_QUEUED}', started_at = NULL,
                        updated_at = ?1
                     WHERE state = '{STATE_IN_FLIGHT}'"
                ),
                vec![Value::Integer(now_millis())],
            )
            .await?;
        Ok(n)
    }

    /// Distinct tags of tasks that are queued or in flight.
    pub(crate) async fn live_tags(&self) -> Result<Vec<String>, TaskQueueError> {
        let conn = self.conn.lock().await;
        let t = &self.table;
        let mut rows = conn
            .query(
                format!(
                    "SELECT DISTINCT tag FROM {t}
                     WHERE state IN ('{STATE_QUEUED}', '{STATE_IN_FLIGHT}')
                       AND tag IS NOT NULL"
                ),
                (),
            )
            .await?;
        let mut tags = Vec::new();
        while let Some(row) = rows.next().await? {
            if let Value::Text(tag) = row.get_value(0)? {
                tags.push(tag);
            }
        }
        Ok(tags)
    }
}

fn id_value(id: &TaskId) -> Value {
    Value::Text(id.get().to_string())
}

/// Store UTF-8 payloads (e.g. JSON) as TEXT so they stay queryable with
/// `json_extract`; anything else as BLOB.
fn bytes_value(bytes: Vec<u8>) -> Value {
    match String::from_utf8(bytes) {
        Ok(text) => Value::Text(text),
        Err(err) => Value::Blob(err.into_bytes()),
    }
}

fn value_bytes(value: Value) -> Result<Vec<u8>, TaskQueueError> {
    match value {
        Value::Text(text) => Ok(text.into_bytes()),
        Value::Blob(bytes) => Ok(bytes),
        other => Err(TaskQueueError::QueueError(format!(
            "unexpected task column value: {other:?}"
        ))),
    }
}

pub(crate) async fn open_database(
    path: impl AsRef<Path>,
) -> Result<Database, TaskQueueError> {
    let path = path.as_ref().to_str().ok_or_else(|| {
        TaskQueueError::QueueError("database path is not valid UTF-8".into())
    })?;
    Ok(Builder::new_local(path).build().await?)
}

/// FIFO task queue stored in a Turso (SQLite-compatible) database.
///
/// See the [module docs](self) for the table layout and caveats.
pub struct TursoTaskQueue<D, S>
where
    S: TaskSerializer,
{
    store: TursoStore,
    _marker: PhantomData<(D, S)>,
}

impl<D, S> TursoTaskQueue<D, S>
where
    S: TaskSerializer,
{
    /// Open (or create) a database file at `path`.
    pub async fn open(
        path: impl AsRef<Path>,
        config: TursoQueueConfig,
    ) -> Result<Self, TaskQueueError> {
        Self::from_database(open_database(path).await?, config).await
    }

    /// In-memory database; contents are lost when the queue is dropped.
    pub async fn in_memory(
        config: TursoQueueConfig,
    ) -> Result<Self, TaskQueueError> {
        Self::open(":memory:", config).await
    }

    /// Use an existing database, e.g. the one the application already keeps
    /// its own tables in.
    pub async fn from_database(
        db: Database,
        config: TursoQueueConfig,
    ) -> Result<Self, TaskQueueError> {
        Ok(Self {
            store: TursoStore::open(db, &config).await?,
            _marker: PhantomData,
        })
    }
}

#[async_trait]
impl<D, S> TaskQueue<D> for TursoTaskQueue<D, S>
where
    D: fmt::Debug + Clone + Serialize + DeserializeOwned + Send + Sync + 'static,
    S: TaskSerializer + Send + Sync,
{
    async fn push(&self, task: &Task<D>) -> Result<(), TaskQueueError> {
        self.store
            .push(
                &task.task_id,
                None,
                S::serialize_task(task)?,
                task.retries,
                unix_millis(task.queued_at),
            )
            .await
    }

    async fn pop(&self) -> Result<Task<D>, TaskQueueError> {
        match self.store.claim(None).await? {
            Some(bytes) => S::deserialize_task(&bytes),
            None => Err(TaskQueueError::QueueEmpty),
        }
    }

    async fn ack(&self, task_id: &TaskId) -> Result<(), TaskQueueError> {
        self.store.ack(task_id).await
    }

    async fn nack(&self, task: &Task<D>) -> Result<(), TaskQueueError> {
        self.store
            .nack(&task.task_id, S::serialize_task(task)?, task.retries)
            .await
    }

    async fn set(&self, task: &Task<D>) -> Result<(), TaskQueueError> {
        self.store
            .set(&task.task_id, S::serialize_task(task)?)
            .await
    }

    async fn recover_inflight(&self) -> Result<u64, TaskQueueError> {
        self.store.recover().await
    }
}

impl<D, S> fmt::Debug for TursoTaskQueue<D, S>
where
    S: TaskSerializer,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TursoTaskQueue")
            .field("table", &self.store.table)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::JsonSerializer;
    use serde::Deserialize;

    #[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
    struct TestData {
        value: u32,
    }

    type Q = TursoTaskQueue<TestData, JsonSerializer>;

    async fn state_of(q: &Q, id: &TaskId) -> Option<String> {
        let conn = q.store.conn.lock().await;
        let mut rows = conn
            .query(
                format!("SELECT state FROM {} WHERE id = ?1", q.store.table),
                vec![id_value(id)],
            )
            .await
            .unwrap();
        rows.next()
            .await
            .unwrap()
            .map(|r| r.get::<String>(0).unwrap())
    }

    #[tokio::test]
    async fn rows_track_state() -> Result<(), TaskQueueError> {
        let q = Q::in_memory(TursoQueueConfig::default()).await?;
        let task = Task::new(TestData { value: 1 });
        q.push(&task).await?;
        assert_eq!(state_of(&q, &task.task_id).await.as_deref(), Some("queued"));

        let mut popped = q.pop().await?;
        assert_eq!(
            state_of(&q, &task.task_id).await.as_deref(),
            Some("in_flight")
        );

        popped.set_retry("boom");
        q.nack(&popped).await?;
        assert_eq!(state_of(&q, &task.task_id).await.as_deref(), Some("failed"));
        assert!(matches!(q.pop().await, Err(TaskQueueError::QueueEmpty)));
        Ok(())
    }

    #[tokio::test]
    async fn ack_with_retention_keeps_done_row() -> Result<(), TaskQueueError> {
        let q = Q::in_memory(TursoQueueConfig {
            done_retention: Some(Duration::from_secs(3600)),
            ..Default::default()
        })
        .await?;
        let task = Task::new(TestData { value: 2 });
        q.push(&task).await?;
        let popped = q.pop().await?;
        q.ack(&popped.task_id).await?;
        assert_eq!(state_of(&q, &task.task_id).await.as_deref(), Some("done"));
        Ok(())
    }

    #[tokio::test]
    async fn ack_without_retention_deletes_row() -> Result<(), TaskQueueError> {
        let q = Q::in_memory(TursoQueueConfig::default()).await?;
        let task = Task::new(TestData { value: 3 });
        q.push(&task).await?;
        let popped = q.pop().await?;
        q.ack(&popped.task_id).await?;
        assert_eq!(state_of(&q, &task.task_id).await, None);
        Ok(())
    }

    #[tokio::test]
    async fn prefixes_isolate_queues() -> Result<(), TaskQueueError> {
        let db = Builder::new_local(":memory:").build().await?;
        let a = Q::from_database(
            db.clone(),
            TursoQueueConfig {
                table_prefix: "a_".into(),
                ..Default::default()
            },
        )
        .await?;
        let b = Q::from_database(
            db,
            TursoQueueConfig {
                table_prefix: "b_".into(),
                ..Default::default()
            },
        )
        .await?;
        a.push(&Task::new(TestData { value: 4 })).await?;
        assert!(matches!(b.pop().await, Err(TaskQueueError::QueueEmpty)));
        assert_eq!(a.pop().await?.payload.value, 4);
        Ok(())
    }

    #[tokio::test]
    async fn rejects_bad_prefix() {
        let res = Q::in_memory(TursoQueueConfig {
            table_prefix: "x; DROP TABLE y; --".into(),
            ..Default::default()
        })
        .await;
        assert!(matches!(res, Err(TaskQueueError::QueueError(_))));
    }

    #[tokio::test]
    async fn json_payload_is_queryable() -> Result<(), TaskQueueError> {
        let q = Q::in_memory(TursoQueueConfig::default()).await?;
        q.push(&Task::new(TestData { value: 77 })).await?;
        let conn = q.store.conn.lock().await;
        let mut rows = conn
            .query(
                format!(
                    "SELECT json_extract(task, '$.payload.value') FROM {}",
                    q.store.table
                ),
                (),
            )
            .await?;
        let row = rows.next().await?.expect("one row");
        assert_eq!(row.get::<i64>(0)?, 77);
        Ok(())
    }
}
