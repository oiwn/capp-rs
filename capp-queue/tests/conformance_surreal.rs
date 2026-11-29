//! SurrealDB conformance: embedded `mem://` always (feature `surrealdb-mem`),
//! and a real server when `SURREAL_URL` is set (feature `surrealdb-ws`, tests
//! are `#[ignore]`d — run with `-- --ignored`).
//!
//! ```sh
//! docker run --rm -p 8000:8000 surrealdb/surrealdb:v3 start \
//!     --user root --pass root memory
//! SURREAL_URL=ws://127.0.0.1:8000 cargo test -p capp-queue \
//!     --features surrealdb-mem,surrealdb-ws --test conformance_surreal -- --ignored
//! ```
#![cfg(feature = "surrealdb-mem")]

mod conformance;

use capp_queue::{
    JsonSerializer, SurrealQueueConfig, SurrealRoundRobinTaskQueue,
    SurrealTaskQueue,
};
use conformance::{Backend, Plain, Tagged};
use surrealdb::{
    Surreal,
    engine::any::{Any, connect},
};

/// Fresh embedded in-memory database. `open()` builds a new queue on a cloned
/// handle, which is how a process restart is simulated.
struct Mem(Surreal<Any>);

async fn mem() -> Surreal<Any> {
    let db = connect("mem://").await.unwrap();
    db.use_ns("capp").use_db("test").await.unwrap();
    db
}

impl Backend<Plain> for Mem {
    type Queue = SurrealTaskQueue<Plain, JsonSerializer, Any>;

    async fn new() -> Self {
        Mem(mem().await)
    }

    async fn open(&self) -> Self::Queue {
        SurrealTaskQueue::new(self.0.clone(), SurrealQueueConfig::default())
            .await
            .unwrap()
    }
}

struct MemRr(Surreal<Any>);

impl Backend<Tagged> for MemRr {
    type Queue = SurrealRoundRobinTaskQueue<Tagged, JsonSerializer, Any>;

    async fn new() -> Self {
        MemRr(mem().await)
    }

    async fn open(&self) -> Self::Queue {
        SurrealRoundRobinTaskQueue::new(
            self.0.clone(),
            SurrealQueueConfig::default(),
        )
        .await
        .unwrap()
    }
}

mod fifo_mem {
    use super::*;
    fifo_suite!(Mem);
}

mod round_robin_mem {
    use super::*;
    rr_suite!(MemRr);
}

#[cfg(feature = "surrealdb-ws")]
mod server {
    use super::*;
    use surrealdb::opt::auth::Root;

    /// Each backend gets its own database on the server, so cases don't
    /// interfere.
    async fn server() -> Surreal<Any> {
        let url = std::env::var("SURREAL_URL")
            .expect("SURREAL_URL must be set for server tests");
        let db = connect(url).await.unwrap();
        db.signin(Root {
            username: std::env::var("SURREAL_USER")
                .unwrap_or_else(|_| "root".into()),
            password: std::env::var("SURREAL_PASS")
                .unwrap_or_else(|_| "root".into()),
        })
        .await
        .unwrap();
        let name = format!("t{}", uuid::Uuid::now_v7().simple());
        // Parallel tests defining namespaces/databases at once can hit
        // retryable write conflicts on the server.
        for attempt in 0.. {
            match db.use_ns("capp_test").use_db(name.clone()).await {
                Ok(_) => break,
                Err(e) if attempt < 10 => {
                    eprintln!("use_db retry {attempt}: {e}");
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
                Err(e) => panic!("use_db failed: {e}"),
            }
        }
        db
    }

    struct Server(Surreal<Any>);

    impl Backend<Plain> for Server {
        type Queue = SurrealTaskQueue<Plain, JsonSerializer, Any>;

        async fn new() -> Self {
            Server(server().await)
        }

        async fn open(&self) -> Self::Queue {
            SurrealTaskQueue::new(self.0.clone(), SurrealQueueConfig::default())
                .await
                .unwrap()
        }
    }

    struct ServerRr(Surreal<Any>);

    impl Backend<Tagged> for ServerRr {
        type Queue = SurrealRoundRobinTaskQueue<Tagged, JsonSerializer, Any>;

        async fn new() -> Self {
            ServerRr(server().await)
        }

        async fn open(&self) -> Self::Queue {
            SurrealRoundRobinTaskQueue::new(
                self.0.clone(),
                SurrealQueueConfig::default(),
            )
            .await
            .unwrap()
        }
    }

    mod fifo {
        use super::*;
        fifo_suite!(Server, #[ignore = "needs a SurrealDB server (SURREAL_URL)"]);
    }

    mod round_robin {
        use super::*;
        rr_suite!(ServerRr, #[ignore = "needs a SurrealDB server (SURREAL_URL)"]);
    }
}
