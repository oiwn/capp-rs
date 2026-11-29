mod conformance;

use capp_queue::{InMemoryTaskQueue, JsonSerializer};
use conformance::{Backend, Plain};

struct Memory;

impl Backend<Plain> for Memory {
    type Queue = InMemoryTaskQueue<Plain, JsonSerializer>;
    const PERSISTENT: bool = false;

    async fn new() -> Self {
        Memory
    }

    async fn open(&self) -> Self::Queue {
        InMemoryTaskQueue::new()
    }
}

fifo_suite!(Memory);
