//! FIFO cases: ordering, ack/nack/set, retry, crash recovery.

use std::{collections::HashSet, sync::Arc};

use capp_queue::{Task, TaskQueue, TaskQueueError};
use tokio::task::JoinSet;

use super::{Backend, Plain};

async fn push<Q: TaskQueue<Plain>>(q: &Q, n: u32) -> Task<Plain> {
    let task = Task::new(Plain { n });
    q.push(&task).await.expect("push");
    task
}

fn assert_empty(res: Result<Task<Plain>, TaskQueueError>) {
    assert!(
        matches!(res, Err(TaskQueueError::QueueEmpty)),
        "expected QueueEmpty, got {res:?}"
    );
}

pub async fn fifo_order<B: Backend<Plain>>() {
    let b = B::new().await;
    let q = b.open().await;
    for n in 0..5 {
        push(&q, n).await;
    }
    for n in 0..5 {
        assert_eq!(q.pop().await.unwrap().payload.n, n);
    }
    assert_empty(q.pop().await);
}

pub async fn empty_pop<B: Backend<Plain>>() {
    let b = B::new().await;
    let q = b.open().await;
    assert_empty(q.pop().await);
}

pub async fn inflight_not_redelivered<B: Backend<Plain>>() {
    let b = B::new().await;
    let q = b.open().await;
    push(&q, 1).await;
    push(&q, 2).await;
    assert_eq!(q.pop().await.unwrap().payload.n, 1);
    assert_eq!(q.pop().await.unwrap().payload.n, 2);
    assert_empty(q.pop().await);
}

pub async fn ack_removes_task<B: Backend<Plain>>() {
    let b = B::new().await;
    let q = b.open().await;
    push(&q, 1).await;
    let popped = q.pop().await.unwrap();
    q.ack(&popped.task_id).await.unwrap();
    assert_empty(q.pop().await);
    // Acked work is not in flight anymore.
    assert_eq!(q.recover_inflight().await.unwrap(), 0);
    assert_empty(q.pop().await);
}

pub async fn nack_is_terminal<B: Backend<Plain>>() {
    let b = B::new().await;
    let q = b.open().await;
    push(&q, 1).await;
    let mut popped = q.pop().await.unwrap();
    popped.set_retry("fail");
    q.nack(&popped).await.unwrap();
    assert_empty(q.pop().await);
    assert_eq!(q.recover_inflight().await.unwrap(), 0);
    assert_empty(q.pop().await);
}

pub async fn retry_push_requeues<B: Backend<Plain>>() {
    let b = B::new().await;
    let q = b.open().await;
    let task = push(&q, 7).await;
    let mut popped = q.pop().await.unwrap();
    popped.set_retry("transient");
    q.push(&popped).await.unwrap();

    let again = q.pop().await.unwrap();
    assert_eq!(again.task_id, task.task_id);
    assert_eq!(again.retries, 1);
    assert_eq!(again.error_msg.as_deref(), Some("transient"));
    q.ack(&again.task_id).await.unwrap();
    assert_eq!(q.recover_inflight().await.unwrap(), 0);
}

pub async fn set_updates_task<B: Backend<Plain>>() {
    let b = B::new().await;
    let q = b.open().await;
    let mut task = push(&q, 3).await;
    task.payload.n = 5;
    q.set(&task).await.unwrap();
    assert_eq!(q.pop().await.unwrap().payload.n, 5);
}

/// Pop, "crash" (drop the queue), reopen, recover: the in-flight task comes
/// back and the never-popped one keeps its place behind it.
pub async fn recover_after_restart<B: Backend<Plain>>() {
    let b = B::new().await;
    let first = b.open().await;
    let a = push(&first, 1).await;
    let c = push(&first, 2).await;
    let popped = first.pop().await.unwrap();
    assert_eq!(popped.task_id, a.task_id);

    let q = if B::PERSISTENT {
        drop(first);
        b.open().await
    } else {
        first
    };
    assert_eq!(q.recover_inflight().await.unwrap(), 1);
    assert_eq!(q.pop().await.unwrap().task_id, a.task_id);
    assert_eq!(q.pop().await.unwrap().task_id, c.task_id);
    assert_empty(q.pop().await);
}

pub async fn concurrent_poppers_no_duplicates<B: Backend<Plain>>() {
    let b = B::new().await;
    let q = Arc::new(b.open().await);
    let total = 60u32;
    for n in 0..total {
        push(&*q, n).await;
    }
    let mut poppers = JoinSet::new();
    for _ in 0..4 {
        let q = q.clone();
        poppers.spawn(async move {
            let mut seen = Vec::new();
            loop {
                match q.pop().await {
                    Ok(t) => {
                        q.ack(&t.task_id).await.unwrap();
                        seen.push(t.payload.n);
                    }
                    Err(TaskQueueError::QueueEmpty) => break,
                    Err(e) => panic!("pop failed: {e:?}"),
                }
            }
            seen
        });
    }
    let mut all = Vec::new();
    while let Some(res) = poppers.join_next().await {
        all.extend(res.unwrap());
    }
    let unique: HashSet<u32> = all.iter().copied().collect();
    assert_eq!(all.len(), total as usize, "a task was delivered twice");
    assert_eq!(unique.len(), total as usize);
}
