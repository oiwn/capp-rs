//! SurrealDB-backed task queue (feature `surrealdb`).
//!
//! The queue is generic over the SurrealDB engine (`Surreal<C>`): pass an
//! embedded handle (`kv-mem`, `kv-surrealkv`, …) or a remote one (`ws://`,
//! `http://`). Enable the engine on your own `surrealdb` dependency, or use
//! this crate's `surrealdb-mem` / `surrealdb-ws` convenience features. Select
//! the namespace and database (`use_ns` / `use_db`) before creating the queue.
//!
//! Records live in table `{prefix}task` (defined on first use) with the record
//! id set to the task uuid:
//!
//! | field         | meaning                                                  |
//! |---------------|----------------------------------------------------------|
//! | `tid`         | task uuid (string)                                       |
//! | `task`        | serialized `Task<D>` (must be UTF-8, e.g. JSON)          |
//! | `state`       | `queued`, `in_flight`, `done` or `failed`                |
//! | `attempts`    | `task.retries` at the last push/nack                     |
//! | `tag`         | round-robin tag (`NONE` for the FIFO queue)              |
//! | `queued_at`   | unix ms, from `task.queued_at`                           |
//! | `started_at`  | unix ms of the last pop                                  |
//! | `finished_at` | unix ms of ack/nack                                      |
//! | `updated_at`  | unix ms of the last write                                |
//!
//! Index: `(state, tag, queued_at)`.
//!
//! `pop` claims with a conditional `UPDATE … WHERE state = 'queued'`, so two
//! consumers (even in different processes against one server) never get the
//! same task; the loser simply tries the next candidate.

use std::{fmt, marker::PhantomData, time::Duration};

use async_trait::async_trait;
use serde::{Serialize, de::DeserializeOwned};
use surrealdb::{Connection, Surreal};
use tokio::sync::Mutex;

use super::sql_common::{
    DEFAULT_TABLE_PREFIX, STATE_DONE, STATE_FAILED, STATE_IN_FLIGHT, STATE_QUEUED,
    now_millis, retention_cutoff, unix_millis, validate_prefix,
};
use crate::{Task, TaskId, TaskQueue, TaskQueueError, TaskSerializer};

/// How many candidate batches `pop` tries when other consumers keep winning
/// the claim race.
const CLAIM_ATTEMPTS: usize = 16;
/// Candidates fetched per batch, so losing one race doesn't cost a query.
const CLAIM_CANDIDATES: usize = 8;

/// Configuration shared by [`SurrealTaskQueue`] and
/// [`SurrealRoundRobinTaskQueue`](super::SurrealRoundRobinTaskQueue).
#[derive(Debug, Clone)]
pub struct SurrealQueueConfig {
    /// Prefix for the table name (`{prefix}task`). ASCII letters, digits and
    /// underscores only. Default: `capp_`.
    pub table_prefix: String,
    /// `None` (default): `ack` deletes the record. `Some(d)`: `ack` marks it
    /// `done` and records finished more than `d` ago are purged on later acks.
    pub done_retention: Option<Duration>,
}

impl Default for SurrealQueueConfig {
    fn default() -> Self {
        Self {
            table_prefix: DEFAULT_TABLE_PREFIX.to_string(),
            done_retention: None,
        }
    }
}

/// Storage shared by the FIFO and round-robin SurrealDB queues.
pub(crate) struct SurrealStore<C: Connection> {
    db: Surreal<C>,
    table: String,
    done_retention: Option<Duration>,
    claim_lock: Mutex<()>,
}

impl<C: Connection> SurrealStore<C> {
    pub(crate) async fn open(
        db: Surreal<C>,
        config: &SurrealQueueConfig,
    ) -> Result<Self, TaskQueueError> {
        validate_prefix(&config.table_prefix)?;
        let t = format!("{}task", config.table_prefix);
        let schema = format!(
            "DEFINE TABLE IF NOT EXISTS {t} SCHEMAFULL;
             DEFINE FIELD IF NOT EXISTS tid ON {t} TYPE string;
             DEFINE FIELD IF NOT EXISTS task ON {t} TYPE string;
             DEFINE FIELD IF NOT EXISTS state ON {t} TYPE string;
             DEFINE FIELD IF NOT EXISTS attempts ON {t} TYPE int;
             DEFINE FIELD IF NOT EXISTS tag ON {t} TYPE option<string>;
             DEFINE FIELD IF NOT EXISTS queued_at ON {t} TYPE int;
             DEFINE FIELD IF NOT EXISTS started_at ON {t} TYPE option<int>;
             DEFINE FIELD IF NOT EXISTS finished_at ON {t} TYPE option<int>;
             DEFINE FIELD IF NOT EXISTS updated_at ON {t} TYPE int;
             DEFINE INDEX IF NOT EXISTS {t}_state_tag_queued ON {t}
                FIELDS state, tag, queued_at;"
        );
        retrying(|| async { db.query(schema.clone()).await?.check() }).await?;

        Ok(Self {
            db,
            table: t,
            done_retention: config.done_retention,
            claim_lock: Mutex::new(()),
        })
    }

    pub(crate) async fn push(
        &self,
        id: &TaskId,
        tag: Option<String>,
        task: Vec<u8>,
        attempts: u32,
        queued_at: i64,
    ) -> Result<(), TaskQueueError> {
        let t = &self.table;
        let sql = format!(
            "UPSERT type::record('{t}', $id) CONTENT {{
                tid: $id,
                task: $task,
                state: '{STATE_QUEUED}',
                attempts: $attempts,
                tag: $tag,
                queued_at: $queued_at,
                started_at: NONE,
                finished_at: NONE,
                updated_at: $now
            }} RETURN NONE"
        );
        let task = text(task)?;
        retrying(|| async {
            self.db
                .query(sql.clone())
                .bind(("id", id_string(id)))
                .bind(("task", task.clone()))
                .bind(("attempts", i64::from(attempts)))
                .bind(("tag", tag.clone()))
                .bind(("queued_at", queued_at))
                .bind(("now", now_millis()))
                .await?
                .check()
        })
        .await?;
        Ok(())
    }

    /// Claim the oldest queued task (optionally within one tag).
    pub(crate) async fn claim(
        &self,
        tag: Option<&str>,
    ) -> Result<Option<Vec<u8>>, TaskQueueError> {
        // Serialize claims within this process; the conditional UPDATE below
        // still guards against consumers in other processes.
        let _claim = self.claim_lock.lock().await;
        let t = &self.table;
        let filter = if tag.is_some() { "AND tag = $tag" } else { "" };
        let select = format!(
            "SELECT tid, queued_at FROM {t}
             WHERE state = '{STATE_QUEUED}' {filter}
             ORDER BY queued_at, tid LIMIT {CLAIM_CANDIDATES}"
        );
        let update = format!(
            "UPDATE type::record('{t}', $id)
             SET state = '{STATE_IN_FLIGHT}',
                 started_at = $now, updated_at = $now
             WHERE state = '{STATE_QUEUED}'
             RETURN AFTER"
        );
        for _ in 0..CLAIM_ATTEMPTS {
            let ids: Vec<String> = retrying(|| async {
                self.db
                    .query(select.clone())
                    .bind(("tag", tag.map(str::to_string)))
                    .await?
                    .take((0, "tid"))
            })
            .await?;
            if ids.is_empty() {
                return Ok(None);
            }

            for id in ids {
                let tasks: Vec<String> = retrying(|| async {
                    self.db
                        .query(update.clone())
                        .bind(("id", id.clone()))
                        .bind(("now", now_millis()))
                        .await?
                        .take((0, "task"))
                })
                .await?;
                if let Some(task) = tasks.into_iter().next() {
                    return Ok(Some(task.into_bytes()));
                }
                // Another consumer claimed it first; try the next candidate.
            }
        }
        Err(TaskQueueError::QueueError(
            "could not claim a task: too much contention".into(),
        ))
    }

    pub(crate) async fn ack(&self, id: &TaskId) -> Result<(), TaskQueueError> {
        let t = &self.table;
        let sql = match self.done_retention {
            None => format!("DELETE type::record('{t}', $id)"),
            Some(_) => format!(
                "UPDATE type::record('{t}', $id)
                 SET state = '{STATE_DONE}',
                     finished_at = $now, updated_at = $now
                 RETURN NONE;
                 DELETE {t}
                 WHERE state = '{STATE_DONE}' AND finished_at < $cutoff;"
            ),
        };
        let cutoff = self.done_retention.map(retention_cutoff);
        retrying(|| async {
            self.db
                .query(sql.clone())
                .bind(("id", id_string(id)))
                .bind(("now", now_millis()))
                .bind(("cutoff", cutoff))
                .await?
                .check()
        })
        .await?;
        Ok(())
    }

    pub(crate) async fn nack(
        &self,
        id: &TaskId,
        task: Vec<u8>,
        attempts: u32,
    ) -> Result<(), TaskQueueError> {
        let t = &self.table;
        let sql = format!(
            "UPDATE type::record('{t}', $id)
             SET state = '{STATE_FAILED}', task = $task,
                 attempts = $attempts,
                 finished_at = $now, updated_at = $now
             RETURN NONE"
        );
        let task = text(task)?;
        retrying(|| async {
            self.db
                .query(sql.clone())
                .bind(("id", id_string(id)))
                .bind(("task", task.clone()))
                .bind(("attempts", i64::from(attempts)))
                .bind(("now", now_millis()))
                .await?
                .check()
        })
        .await?;
        Ok(())
    }

    pub(crate) async fn set(
        &self,
        id: &TaskId,
        task: Vec<u8>,
    ) -> Result<(), TaskQueueError> {
        let t = &self.table;
        let sql = format!(
            "UPDATE type::record('{t}', $id)
             SET task = $task, updated_at = $now RETURN NONE"
        );
        let task = text(task)?;
        retrying(|| async {
            self.db
                .query(sql.clone())
                .bind(("id", id_string(id)))
                .bind(("task", task.clone()))
                .bind(("now", now_millis()))
                .await?
                .check()
        })
        .await?;
        Ok(())
    }

    pub(crate) async fn recover(&self) -> Result<u64, TaskQueueError> {
        let t = &self.table;
        let sql = format!(
            "UPDATE {t} SET state = '{STATE_QUEUED}', started_at = NONE,
                updated_at = $now
             WHERE state = '{STATE_IN_FLIGHT}'
             RETURN tid"
        );
        let ids: Vec<String> = retrying(|| async {
            self.db
                .query(sql.clone())
                .bind(("now", now_millis()))
                .await?
                .take((0, "tid"))
        })
        .await?;
        Ok(ids.len() as u64)
    }

    /// Tags of tasks that are queued or in flight (may contain duplicates).
    pub(crate) async fn live_tags(&self) -> Result<Vec<String>, TaskQueueError> {
        let t = &self.table;
        let sql = format!(
            "SELECT VALUE tag FROM {t}
             WHERE state IN ['{STATE_QUEUED}', '{STATE_IN_FLIGHT}']
               AND tag != NONE"
        );
        retrying(|| async { self.db.query(sql.clone()).await?.take(0) }).await
    }
}

/// How many times a statement is retried on a retryable transaction conflict.
const CONFLICT_RETRIES: u32 = 8;

/// SurrealDB reports optimistic write conflicts as retryable errors; only the
/// message distinguishes them.
fn is_retryable(err: &surrealdb::Error) -> bool {
    let msg = err.to_string();
    msg.contains("can be retried") || msg.contains("Transaction conflict")
}

/// Run `op`, retrying with a short backoff while it fails with a retryable
/// transaction conflict.
async fn retrying<T, F, Fut>(mut op: F) -> Result<T, TaskQueueError>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, surrealdb::Error>>,
{
    let mut attempt = 0;
    loop {
        match op().await {
            Err(err) if attempt < CONFLICT_RETRIES && is_retryable(&err) => {
                attempt += 1;
                tokio::time::sleep(Duration::from_millis(2u64 << attempt)).await;
            }
            res => return res.map_err(TaskQueueError::from),
        }
    }
}

fn id_string(id: &TaskId) -> String {
    id.get().to_string()
}

fn text(bytes: Vec<u8>) -> Result<String, TaskQueueError> {
    String::from_utf8(bytes).map_err(|_| {
        TaskQueueError::Serialization(
            "the SurrealDB backend needs a UTF-8 serializer (e.g. JSON)".into(),
        )
    })
}

/// FIFO task queue stored in SurrealDB.
///
/// See the [module docs](self) for the record layout.
pub struct SurrealTaskQueue<D, S, C>
where
    S: TaskSerializer,
    C: Connection,
{
    store: SurrealStore<C>,
    _marker: PhantomData<(D, S)>,
}

impl<D, S, C> SurrealTaskQueue<D, S, C>
where
    S: TaskSerializer,
    C: Connection,
{
    /// Create the queue on a connected handle (namespace and database already
    /// selected). Defines the table and index if they don't exist.
    pub async fn new(
        db: Surreal<C>,
        config: SurrealQueueConfig,
    ) -> Result<Self, TaskQueueError> {
        Ok(Self {
            store: SurrealStore::open(db, &config).await?,
            _marker: PhantomData,
        })
    }
}

#[async_trait]
impl<D, S, C> TaskQueue<D> for SurrealTaskQueue<D, S, C>
where
    D: fmt::Debug + Clone + Serialize + DeserializeOwned + Send + Sync + 'static,
    S: TaskSerializer + Send + Sync,
    C: Connection,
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

impl<D, S, C> fmt::Debug for SurrealTaskQueue<D, S, C>
where
    S: TaskSerializer,
    C: Connection,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SurrealTaskQueue")
            .field("table", &self.store.table)
            .finish()
    }
}

#[cfg(all(test, feature = "surrealdb-mem"))]
mod tests {
    use super::*;
    use crate::JsonSerializer;
    use serde::Deserialize;
    use surrealdb::engine::any::{Any, connect};

    #[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
    struct TestData {
        value: u32,
    }

    type Q = SurrealTaskQueue<TestData, JsonSerializer, Any>;

    async fn mem() -> Surreal<Any> {
        let db = connect("mem://").await.unwrap();
        db.use_ns("capp").use_db("test").await.unwrap();
        db
    }

    async fn state_of(q: &Q, id: &TaskId) -> Option<String> {
        let mut res = q
            .store
            .db
            .query(format!(
                "SELECT VALUE state FROM type::record('{}', $id)",
                q.store.table
            ))
            .bind(("id", id_string(id)))
            .await
            .unwrap();
        let states: Vec<String> = res.take(0).unwrap();
        states.into_iter().next()
    }

    #[tokio::test]
    async fn records_track_state() -> Result<(), TaskQueueError> {
        let q = Q::new(mem().await, SurrealQueueConfig::default()).await?;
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
    async fn ack_with_retention_keeps_done_record() -> Result<(), TaskQueueError> {
        let q = Q::new(
            mem().await,
            SurrealQueueConfig {
                done_retention: Some(Duration::from_secs(3600)),
                ..Default::default()
            },
        )
        .await?;
        let task = Task::new(TestData { value: 2 });
        q.push(&task).await?;
        let popped = q.pop().await?;
        q.ack(&popped.task_id).await?;
        assert_eq!(state_of(&q, &task.task_id).await.as_deref(), Some("done"));
        Ok(())
    }

    #[tokio::test]
    async fn ack_without_retention_deletes_record() -> Result<(), TaskQueueError> {
        let q = Q::new(mem().await, SurrealQueueConfig::default()).await?;
        let task = Task::new(TestData { value: 3 });
        q.push(&task).await?;
        let popped = q.pop().await?;
        q.ack(&popped.task_id).await?;
        assert_eq!(state_of(&q, &task.task_id).await, None);
        Ok(())
    }

    #[tokio::test]
    async fn rejects_bad_prefix() {
        let res = Q::new(
            mem().await,
            SurrealQueueConfig {
                table_prefix: "x; REMOVE TABLE y".into(),
                ..Default::default()
            },
        )
        .await;
        assert!(matches!(res, Err(TaskQueueError::QueueError(_))));
    }
}
