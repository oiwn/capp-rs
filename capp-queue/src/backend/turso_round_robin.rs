//! Round-robin Turso task queue (feature `turso`).
//!
//! Same table layout as [`TursoTaskQueue`](super::TursoTaskQueue) with the
//! `tag` column set from [`HasTagKey`]. Pops rotate across tags the same way
//! [`FjallRoundRobinTaskQueue`](crate::FjallRoundRobinTaskQueue) does, so one
//! slow or deep source can't starve the others. FIFO order is kept within a
//! tag.

use std::{fmt, marker::PhantomData, path::Path};

use async_trait::async_trait;
use serde::{Serialize, de::DeserializeOwned};
use tokio::sync::Mutex;
use turso::Database;

use super::{
    rotation::RotationState,
    sql_common::unix_millis,
    turso::{TursoQueueConfig, TursoStore, open_database},
};
use crate::{HasTagKey, Task, TaskId, TaskQueue, TaskQueueError, TaskSerializer};

/// Round-robin task queue stored in a Turso database.
pub struct TursoRoundRobinTaskQueue<D, S>
where
    D: HasTagKey,
    S: TaskSerializer,
{
    store: TursoStore,
    state: Mutex<RotationState>,
    _marker: PhantomData<(D, S)>,
}

impl<D, S> TursoRoundRobinTaskQueue<D, S>
where
    D: HasTagKey,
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

    /// Use an existing database.
    pub async fn from_database(
        db: Database,
        config: TursoQueueConfig,
    ) -> Result<Self, TaskQueueError> {
        let store = TursoStore::open(db, &config).await?;
        let state = RotationState::from_tags(store.live_tags().await?);
        Ok(Self {
            store,
            state: Mutex::new(state),
            _marker: PhantomData,
        })
    }
}

#[async_trait]
impl<D, S> TaskQueue<D> for TursoRoundRobinTaskQueue<D, S>
where
    D: HasTagKey
        + fmt::Debug
        + Clone
        + Serialize
        + DeserializeOwned
        + Send
        + Sync
        + 'static,
    S: TaskSerializer + Send + Sync,
{
    async fn push(&self, task: &Task<D>) -> Result<(), TaskQueueError> {
        let tag = task.payload.get_tag_value().to_string();
        let mut state = self.state.lock().await;
        self.store
            .push(
                &task.task_id,
                Some(tag.clone()),
                S::serialize_task(task)?,
                task.retries,
                unix_millis(task.queued_at),
            )
            .await?;
        state.ensure(&tag);
        Ok(())
    }

    async fn pop(&self) -> Result<Task<D>, TaskQueueError> {
        let mut state = self.state.lock().await;
        for (idx, tag) in state.scan() {
            // An empty tag stays in rotation; it's checked again next pop.
            if let Some(bytes) = self.store.claim(Some(&tag)).await? {
                state.advance_past(idx);
                return S::deserialize_task(&bytes);
            }
        }
        Err(TaskQueueError::QueueEmpty)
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
        let mut state = self.state.lock().await;
        let recovered = self.store.recover().await?;
        for tag in self.store.live_tags().await? {
            state.ensure(&tag);
        }
        Ok(recovered)
    }
}

impl<D, S> fmt::Debug for TursoRoundRobinTaskQueue<D, S>
where
    D: HasTagKey,
    S: TaskSerializer,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TursoRoundRobinTaskQueue").finish()
    }
}
