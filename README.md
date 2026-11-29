![Crates.io Downloads (recent)](https://img.shields.io/crates/dr/capp)
![GitHub License](https://img.shields.io/github/license/oiwn/capp-rs)
[![codecov](https://codecov.io/gh/oiwn/capp-rs/graph/badge.svg?token=36RWDWOO0J)](https://codecov.io/gh/oiwn/capp-rs)
[![dependency status](https://deps.rs/repo/github/oiwn/capp-rs/status.svg)](https://deps.rs/repo/github/oiwn/capp-rs)

# CAPP (Comprehensive Asynchronous Parallel Processing)

Rust library providing a framework for building efficient web crawlers and
asynchronous task processing systems with multiple backend support.

## Features

- **Task Queues**: Fjall (default persistent backend), in-memory, Turso and SurrealDB backends
- **Mailbox Runtime**: Tower-native dispatcher/workers with retries, backpressure, and control signals
- **Dead Letter Queue (DLQ)**: Automatic handling of failed tasks
- **Round-Robin Processing**: Fair task distribution across different domains
- **Health Checks**: Built-in monitoring capabilities
- **Flexible Architecture**: Modular design supporting custom task types and processors

## Installation

Add to your `Cargo.toml`:

```toml
[dependencies]
capp = "0.8"

# Optional features
capp = { version = "0.8", features = ["router", "turso"] }
```

Rust 1.95 or newer is required.

## Usage

### Basic Example

```rust
use std::{sync::Arc, time::Duration};
use capp::{
    manager::{MailboxConfig, ServiceRequest, build_service_stack, spawn_mailbox_runtime},
    queue::{InMemoryTaskQueue, JsonSerializer, Task},
};
use serde::{Deserialize, Serialize};
use tower::{BoxError, ServiceBuilder, service_fn};

#[derive(Debug, Clone, Serialize, Deserialize)]
struct TaskData {
    value: u32,
}

#[tokio::main]
async fn main() -> Result<(), BoxError> {
    let queue = Arc::new(InMemoryTaskQueue::<TaskData, JsonSerializer>::new());
    let ctx = Arc::new(());

    let inner = ServiceBuilder::new().concurrency_limit(4).service(service_fn(
        |req: ServiceRequest<TaskData, ()>| async move {
            println!("processing {}", req.task.payload.value);
            Ok::<(), BoxError>(())
        },
    ));
    let service = build_service_stack(inner, Default::default());

    let runtime = spawn_mailbox_runtime(
        queue,
        ctx,
        service,
        MailboxConfig {
            dequeue_backoff: Duration::from_millis(25),
            stop_when_idle: true,
            ..Default::default()
        },
    );

    runtime
        .producer
        .enqueue(Task::new(TaskData { value: 42 }))
        .await?;

    runtime.join().await;
    Ok(())
}
```

## Configuration

Configure via TOML files:

```toml
[app]
threads = 4
max_queue = 500

[http]
timeout = 30
connect_timeout = 10

[http.proxy]
use = true
uri = "http://proxy.example.com:8080"
```

## Features

- **http**: HTTP client functionality with proxy support
- **router**: URL classification and routing
- **healthcheck**: System health monitoring
- **cache**: Cache helpers
- **urls**: URL parsing helpers
- **stats-http**: HTTP stats endpoint for mailbox runtime
- **observability**: OTLP metrics export
- **turso**: Turso (SQLite-compatible) queue backend
- **surrealdb**: SurrealDB queue backend (`surrealdb-mem` / `surrealdb-ws` also
  enable the embedded in-memory or WebSocket engine)

## Queue Backends

Every backend implements `TaskQueue<D>` with the same semantics, and
`capp-queue/tests/conformance` checks that for all of them.

| Backend | Type(s) | Feature | Storage |
|---|---|---|---|
| In-memory | `InMemoryTaskQueue` | always | process memory |
| Fjall | `FjallTaskQueue`, `FjallRoundRobinTaskQueue` | `fjall` (default) | LSM directory |
| Turso | `TursoTaskQueue`, `TursoRoundRobinTaskQueue` | `turso` | SQLite-compatible file or `:memory:` |
| SurrealDB | `SurrealTaskQueue`, `SurrealRoundRobinTaskQueue` | `surrealdb` | any `Surreal<C>` engine (mem, surrealkv, ws, http) |

Shared semantics:

- `push` enqueues a task. Pushing an existing id requeues it, which is the
  retry path.
- `pop` atomically claims the oldest queued task and marks it in flight.
- `ack` removes the task. The SQL backends can instead keep it as `done` for
  a retention window.
- `nack` is terminal: the task goes to the DLQ, or the `failed` state in the
  SQL backends.
- `recover_inflight` returns tasks left in flight by a crashed process to
  their original FIFO position. Call it at startup.
- Round-robin variants rotate across `HasTagKey` tags, so one slow source
  can't starve the others.

### Turso

```rust
use capp::queue::{TursoQueueConfig, TursoTaskQueue, JsonSerializer};

let queue = TursoTaskQueue::<MyTask, JsonSerializer>::open(
    "app.db",
    TursoQueueConfig { table_prefix: "crawl_".into(), ..Default::default() },
)
.await?;
```

- Tables are created on first open (`{prefix}tasks`, indexed on
  `(state, tag, queued_at)`).
- Use `from_database` to share a file with your own tables, and a
  `table_prefix` per queue to keep several queues in one file.
- The payload is JSON text, so you can query it with plain SQL, e.g.
  `SELECT state, tag, count(*) FROM crawl_tasks GROUP BY state, tag`.
- Use one process per database file. Multi-process access depends on Turso's
  experimental WAL coordination and isn't supported here.
- `use_mvcc: true` switches to `BEGIN CONCURRENT`. MVCC keeps its log outside
  the WAL, so WAL-shipping backups (e.g. Litestream) may not capture it.
- See `examples/turso_queue.rs`.

### SurrealDB

```rust
use capp::queue::{SurrealQueueConfig, SurrealTaskQueue, JsonSerializer};
use capp::queue::surrealdb::engine::any::connect;

let db = connect("mem://").await?; // or "ws://host:8000", "surrealkv://path"
db.use_ns("app").use_db("crawl").await?;
let queue = SurrealTaskQueue::<MyTask, JsonSerializer, _>::new(db, SurrealQueueConfig::default()).await?;
```

- Claims use a conditional `UPDATE … WHERE state = 'queued'`, so several
  processes can safely share one SurrealDB server.
- SurrealDB is BSL-1.1 licensed. It is only pulled in by the optional
  feature.
- Unoptimized (debug/test) builds of SurrealDB need a larger thread stack.
  This repo sets `RUST_MIN_STACK` in `.cargo/config.toml`.

## License

MIT

## Contributing

Contributions welcome! Please read non-existent guidelines and submit PRs.
