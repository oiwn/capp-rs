#![cfg(feature = "fjall")]

mod conformance;

use capp_queue::{FjallRoundRobinTaskQueue, FjallTaskQueue, JsonSerializer};
use conformance::{Backend, Plain, Tagged};
use tempfile::TempDir;

struct Fjall(TempDir);

impl Backend<Plain> for Fjall {
    type Queue = FjallTaskQueue<Plain, JsonSerializer>;

    async fn new() -> Self {
        Fjall(tempfile::tempdir().unwrap())
    }

    async fn open(&self) -> Self::Queue {
        FjallTaskQueue::open(self.0.path()).unwrap()
    }
}

struct FjallRr(TempDir);

impl Backend<Tagged> for FjallRr {
    type Queue = FjallRoundRobinTaskQueue<Tagged, JsonSerializer>;

    async fn new() -> Self {
        FjallRr(tempfile::tempdir().unwrap())
    }

    async fn open(&self) -> Self::Queue {
        FjallRoundRobinTaskQueue::open(self.0.path()).unwrap()
    }
}

mod fifo {
    use super::*;
    fifo_suite!(Fjall);
}

mod round_robin {
    use super::*;
    rr_suite!(FjallRr);
}
