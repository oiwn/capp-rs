#![cfg(feature = "turso")]

mod conformance;

use capp_queue::{
    JsonSerializer, TursoQueueConfig, TursoRoundRobinTaskQueue, TursoTaskQueue,
};
use conformance::{Backend, Plain, Tagged};
use tempfile::TempDir;

fn db_path(dir: &TempDir) -> std::path::PathBuf {
    dir.path().join("queue.db")
}

/// File-backed database, WAL mode (`BEGIN IMMEDIATE`).
struct TursoFile(TempDir);

impl Backend<Plain> for TursoFile {
    type Queue = TursoTaskQueue<Plain, JsonSerializer>;

    async fn new() -> Self {
        TursoFile(tempfile::tempdir().unwrap())
    }

    async fn open(&self) -> Self::Queue {
        TursoTaskQueue::open(db_path(&self.0), TursoQueueConfig::default())
            .await
            .unwrap()
    }
}

/// File-backed database in MVCC mode (`BEGIN CONCURRENT`).
struct TursoMvcc(TempDir);

impl Backend<Plain> for TursoMvcc {
    type Queue = TursoTaskQueue<Plain, JsonSerializer>;

    async fn new() -> Self {
        TursoMvcc(tempfile::tempdir().unwrap())
    }

    async fn open(&self) -> Self::Queue {
        TursoTaskQueue::open(
            db_path(&self.0),
            TursoQueueConfig {
                use_mvcc: true,
                ..Default::default()
            },
        )
        .await
        .unwrap()
    }
}

struct TursoRr(TempDir);

impl Backend<Tagged> for TursoRr {
    type Queue = TursoRoundRobinTaskQueue<Tagged, JsonSerializer>;

    async fn new() -> Self {
        TursoRr(tempfile::tempdir().unwrap())
    }

    async fn open(&self) -> Self::Queue {
        TursoRoundRobinTaskQueue::open(
            db_path(&self.0),
            TursoQueueConfig::default(),
        )
        .await
        .unwrap()
    }
}

mod fifo_file {
    use super::*;
    fifo_suite!(TursoFile);
}

mod fifo_mvcc {
    use super::*;
    fifo_suite!(TursoMvcc);
}

mod round_robin {
    use super::*;
    rr_suite!(TursoRr);
}
