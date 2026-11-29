pub mod backend;
pub mod dispatch;
pub mod queue;
pub mod serializers;
pub mod task;

#[cfg(feature = "fjall")]
pub use crate::backend::FjallRoundRobinTaskQueue;
#[cfg(feature = "fjall")]
pub use crate::backend::FjallTaskQueue;
pub use crate::backend::InMemoryTaskQueue;
#[cfg(feature = "surrealdb")]
pub use crate::backend::{
    SurrealQueueConfig, SurrealRoundRobinTaskQueue, SurrealTaskQueue,
};
#[cfg(feature = "turso")]
pub use crate::backend::{
    TursoQueueConfig, TursoRoundRobinTaskQueue, TursoTaskQueue,
};
pub use crate::dispatch::{
    ProducerError, ProducerHandle, ProducerMsg, WorkerResult,
};
pub use crate::queue::{AbstractTaskQueue, HasTagKey, TaskQueue};
pub use crate::serializers::{JsonSerializer, TaskSerializer};
pub use crate::task::{Task, TaskId, TaskStatus};

/// Re-exported database drivers, so callers can build a handle with exactly
/// the version this crate was compiled against.
#[cfg(feature = "surrealdb")]
pub use surrealdb;
#[cfg(feature = "turso")]
pub use turso;

use thiserror::Error;

#[derive(Error, Debug)]
#[non_exhaustive]
pub enum TaskQueueError {
    #[error("Queue error: {0}")]
    QueueError(String),
    #[error("Ser/De error: {0}")]
    SerdeError(String),
    #[error("Serialization error: {0}")]
    Serialization(String),
    #[error("Deserialization error: {0}")]
    Deserialization(String),
    #[error("Task not found: {0}")]
    TaskNotFound(TaskId),
    #[error("Queue is empty")]
    QueueEmpty,
    #[cfg(feature = "fjall")]
    #[error("Fjall error")]
    FjallError(#[from] fjall::Error),
    #[cfg(feature = "turso")]
    #[error("Turso error: {0}")]
    Turso(#[from] turso::Error),
    #[cfg(feature = "surrealdb")]
    #[error("SurrealDB error: {0}")]
    Surreal(#[from] surrealdb::Error),
}
