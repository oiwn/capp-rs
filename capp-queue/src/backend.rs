#[cfg(feature = "fjall")]
pub mod fjall;
#[cfg(feature = "fjall")]
pub mod fjall_round_robin;
pub mod memory;
#[cfg(any(feature = "fjall", feature = "turso", feature = "surrealdb"))]
pub(crate) mod rotation;
#[cfg(any(feature = "turso", feature = "surrealdb"))]
pub(crate) mod sql_common;
#[cfg(feature = "surrealdb")]
pub mod surreal;
#[cfg(feature = "surrealdb")]
pub mod surreal_round_robin;
#[cfg(feature = "turso")]
pub mod turso;
#[cfg(feature = "turso")]
pub mod turso_round_robin;

#[cfg(feature = "fjall")]
pub use fjall::FjallTaskQueue;
#[cfg(feature = "fjall")]
pub use fjall_round_robin::FjallRoundRobinTaskQueue;
pub use memory::InMemoryTaskQueue;
#[cfg(feature = "surrealdb")]
pub use surreal::{SurrealQueueConfig, SurrealTaskQueue};
#[cfg(feature = "surrealdb")]
pub use surreal_round_robin::SurrealRoundRobinTaskQueue;
#[cfg(feature = "turso")]
pub use turso::{TursoQueueConfig, TursoTaskQueue};
#[cfg(feature = "turso")]
pub use turso_round_robin::TursoRoundRobinTaskQueue;
