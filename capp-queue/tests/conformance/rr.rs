//! Round-robin cases: fairness across tags, recovery, concurrency.
//!
//! Ported from the original fjall-only `tests/round_robin.rs`.

use std::{collections::HashMap, sync::Arc, time::Duration};

use capp_queue::{Task, TaskQueue, TaskQueueError};
use tokio::task::JoinSet;

use super::{Backend, Tagged};

async fn push<Q: TaskQueue<Tagged>>(q: &Q, site: &str, n: u32) {
    q.push(&Task::new(Tagged {
        site: site.to_string(),
        n,
    }))
    .await
    .expect("push");
}

async fn pop_site<Q: TaskQueue<Tagged>>(q: &Q) -> String {
    q.pop().await.expect("pop").payload.site
}

async fn pop_sites<Q: TaskQueue<Tagged>>(q: &Q, count: usize) -> Vec<String> {
    let mut seq = Vec::with_capacity(count);
    for _ in 0..count {
        seq.push(pop_site(q).await);
    }
    seq
}

pub async fn pop_rotates_across_tags<B: Backend<Tagged>>() {
    let b = B::new().await;
    let q = b.open().await;
    for n in 0..4 {
        push(&q, "a", n).await;
        push(&q, "b", n).await;
        push(&q, "c", n).await;
    }
    let expected: Vec<String> = std::iter::repeat_n(["a", "b", "c"], 4)
        .flatten()
        .map(String::from)
        .collect();
    assert_eq!(pop_sites(&q, 12).await, expected);
    assert!(matches!(q.pop().await, Err(TaskQueueError::QueueEmpty)));
}

pub async fn pop_skips_unpushed_tags<B: Backend<Tagged>>() {
    let b = B::new().await;
    let q = b.open().await;
    for n in 0..3 {
        push(&q, "a", n).await;
        push(&q, "c", n).await;
    }
    assert_eq!(pop_sites(&q, 6).await, ["a", "c", "a", "c", "a", "c"]);
}

pub async fn drained_tag_is_skipped_not_evicted<B: Backend<Tagged>>() {
    let b = B::new().await;
    let q = b.open().await;
    push(&q, "a", 0).await;
    push(&q, "b", 0).await;
    push(&q, "c", 0).await;
    push(&q, "c", 1).await;
    push(&q, "d", 0).await;
    push(&q, "d", 1).await;

    assert_eq!(pop_site(&q).await, "a");
    assert_eq!(pop_site(&q).await, "b");
    // a and b are empty but stay in rotation (skipped, not evicted).
    assert_eq!(pop_sites(&q, 4).await, ["c", "d", "c", "d"]);
}

pub async fn refilled_tag_becomes_poppable_again<B: Backend<Tagged>>() {
    let b = B::new().await;
    let q = b.open().await;
    push(&q, "a", 0).await;
    push(&q, "b", 0).await;
    push(&q, "b", 1).await;

    assert_eq!(pop_site(&q).await, "a"); // a empty, still in rotation
    push(&q, "a", 1).await;
    // Cursor is at b; a is due right after b's next turn.
    assert_eq!(pop_sites(&q, 3).await, ["b", "a", "b"]);
}

/// A tag that drains and later refills is served at its normal rotation
/// turn, not pushed behind every other active tag.
pub async fn drained_tag_resumes_at_original_slot_not_tail<B: Backend<Tagged>>() {
    let b = B::new().await;
    let q = b.open().await;
    push(&q, "a", 0).await;
    push(&q, "b", 0).await;
    push(&q, "c", 0).await;

    assert_eq!(pop_site(&q).await, "a");
    assert_eq!(pop_site(&q).await, "b");
    push(&q, "b", 1).await;
    assert_eq!(pop_site(&q).await, "c");
    push(&q, "c", 1).await;

    // a sits empty through two more full laps while b and c keep cycling.
    for _ in 0..2 {
        assert_eq!(pop_site(&q).await, "b");
        push(&q, "b", 99).await;
        assert_eq!(pop_site(&q).await, "c");
        push(&q, "c", 99).await;
    }

    // The moment a has work again, it's next -- no tail penalty.
    push(&q, "a", 1).await;
    assert_eq!(pop_site(&q).await, "a");
}

pub async fn pop_drains_remaining_when_some_tags_empty<B: Backend<Tagged>>() {
    let b = B::new().await;
    let q = b.open().await;
    for n in 0..10 {
        push(&q, "a", n).await;
    }
    push(&q, "b", 0).await;

    let mut seq = Vec::new();
    while let Ok(t) = q.pop().await {
        seq.push(t.payload.site);
    }
    assert_eq!(seq.len(), 11);
    assert_eq!(seq[0], "a");
    assert_eq!(seq[1], "b");
    assert!(seq[2..].iter().all(|s| s == "a"));
}

pub async fn new_tag_joins_rotation_mid_run<B: Backend<Tagged>>() {
    let b = B::new().await;
    let q = b.open().await;
    for n in 0..3 {
        push(&q, "a", n).await;
        push(&q, "b", n).await;
    }
    assert_eq!(pop_site(&q).await, "a");
    assert_eq!(pop_site(&q).await, "b");
    push(&q, "c", 0).await;
    push(&q, "c", 1).await;
    assert_eq!(pop_sites(&q, 6).await, ["a", "b", "c", "a", "b", "c"]);
}

/// Several tags empty at once and refilled in reverse order must still be
/// served in their original rotation order, not refill order.
pub async fn refill_order_does_not_reshuffle_rotation<B: Backend<Tagged>>() {
    let b = B::new().await;
    let q = b.open().await;
    push(&q, "thick_a", 0).await;
    push(&q, "thick_a", 1).await;
    push(&q, "thick_b", 0).await;
    push(&q, "thick_b", 1).await;
    push(&q, "slow1", 0).await;
    push(&q, "slow2", 0).await;
    push(&q, "slow3", 0).await;

    for expected in ["thick_a", "thick_b", "slow1", "slow2", "slow3"] {
        assert_eq!(pop_site(&q).await, expected);
    }

    push(&q, "slow3", 1).await;
    push(&q, "slow2", 1).await;
    push(&q, "slow1", 1).await;

    for expected in ["thick_a", "thick_b", "slow1", "slow2", "slow3"] {
        assert_eq!(pop_site(&q).await, expected);
    }
}

pub async fn basic_contract<B: Backend<Tagged>>() {
    let b = B::new().await;
    let q = b.open().await;
    assert!(matches!(q.pop().await, Err(TaskQueueError::QueueEmpty)));

    let mut t = Task::new(Tagged {
        site: "a".into(),
        n: 3,
    });
    q.push(&t).await.unwrap();
    t.payload.n = 5;
    q.set(&t).await.unwrap();
    let popped = q.pop().await.unwrap();
    assert_eq!(popped.payload.n, 5);
    q.ack(&popped.task_id).await.unwrap();
    assert!(matches!(q.pop().await, Err(TaskQueueError::QueueEmpty)));

    push(&q, "a", 99).await;
    let mut popped = q.pop().await.unwrap();
    popped.set_retry("fail");
    q.nack(&popped).await.unwrap();
    assert!(matches!(q.pop().await, Err(TaskQueueError::QueueEmpty)));
    assert_eq!(q.recover_inflight().await.unwrap(), 0);
}

pub async fn push_retry_clears_inflight<B: Backend<Tagged>>() {
    let b = B::new().await;
    let q = b.open().await;
    let mut t = Task::new(Tagged {
        site: "a".into(),
        n: 14,
    });
    q.push(&t).await.unwrap();
    let _ = q.pop().await.unwrap();
    t.set_retry("transient");
    q.push(&t).await.unwrap();

    let q = if B::PERSISTENT {
        drop(q);
        b.open().await
    } else {
        q
    };
    assert_eq!(q.recover_inflight().await.unwrap(), 0);
    assert_eq!(q.pop().await.unwrap().payload.n, 14);
}

pub async fn recover_inflight_restores_per_tag<B: Backend<Tagged>>() {
    let b = B::new().await;
    let first = b.open().await;
    for n in 0..3 {
        push(&first, "a", n).await;
        push(&first, "b", n).await;
    }
    let mut captured = Vec::new();
    for _ in 0..4 {
        let t = first.pop().await.unwrap();
        captured.push((t.payload.site, t.payload.n));
    }

    let q = if B::PERSISTENT {
        drop(first);
        b.open().await
    } else {
        first
    };
    assert_eq!(q.recover_inflight().await.unwrap(), 4);

    let mut drained = Vec::new();
    while let Ok(t) = q.pop().await {
        drained.push((t.payload.site, t.payload.n));
    }
    assert_eq!(drained.len(), 6);
    assert_eq!(drained.iter().filter(|(s, _)| s == "a").count(), 3);
    assert_eq!(drained.iter().filter(|(s, _)| s == "b").count(), 3);
    for item in &captured {
        assert!(drained.contains(item));
    }
}

pub async fn restart_recovers_tag_list<B: Backend<Tagged>>() {
    if !B::PERSISTENT {
        return;
    }
    let b = B::new().await;
    {
        let q = b.open().await;
        push(&q, "b", 0).await;
        push(&q, "a", 0).await;
        push(&q, "b", 1).await;
        push(&q, "a", 1).await;
    }
    let q = b.open().await;
    // Rotation is rebuilt sorted, so a comes before b.
    assert_eq!(pop_sites(&q, 4).await, ["a", "b", "a", "b"]);
}

async fn drain_counting<Q>(
    q: Arc<Q>,
    total: usize,
    poppers: usize,
) -> HashMap<String, usize>
where
    Q: TaskQueue<Tagged> + Send + Sync + 'static,
{
    let counts = Arc::new(tokio::sync::Mutex::new(HashMap::new()));
    let mut set = JoinSet::new();
    for _ in 0..poppers {
        let q = q.clone();
        let counts = counts.clone();
        set.spawn(async move {
            loop {
                match q.pop().await {
                    Ok(t) => {
                        let mut c = counts.lock().await;
                        *c.entry(t.payload.site).or_insert(0usize) += 1;
                        if c.values().sum::<usize>() == total {
                            break;
                        }
                    }
                    Err(TaskQueueError::QueueEmpty) => {
                        tokio::time::sleep(Duration::from_millis(2)).await;
                        if counts.lock().await.values().sum::<usize>() == total {
                            break;
                        }
                    }
                    Err(e) => panic!("pop failed: {e:?}"),
                }
            }
        });
    }
    while let Some(res) = set.join_next().await {
        res.unwrap();
    }
    counts.lock().await.clone()
}

pub async fn concurrent_push_pop_fair<B: Backend<Tagged>>() {
    let b = B::new().await;
    let q = Arc::new(b.open().await);
    let tags = ["x", "y", "z"];
    let per_tag = 50usize;

    let mut pushers = JoinSet::new();
    for tag in tags {
        let q = q.clone();
        pushers.spawn(async move {
            for n in 0..per_tag {
                push(&*q, tag, n as u32).await;
            }
        });
    }
    while let Some(res) = pushers.join_next().await {
        res.unwrap();
    }

    let counts = drain_counting(q, tags.len() * per_tag, 4).await;
    for tag in tags {
        assert_eq!(counts.get(tag).copied().unwrap_or(0), per_tag);
    }
}

/// A thin tag pushed slowly while poppers race on deep tags is still fully
/// served (the original starvation shape).
pub async fn thin_tag_survives_interleaved_drain_under_concurrency<
    B: Backend<Tagged>,
>() {
    let b = B::new().await;
    let q = Arc::new(b.open().await);

    for n in 0..100u32 {
        push(&*q, "thick_a", n).await;
        push(&*q, "thick_b", n).await;
    }
    push(&*q, "thin", 0).await;

    let thin_total = 20u32;
    let q2 = q.clone();
    let thin_pusher = tokio::spawn(async move {
        for n in 1..thin_total {
            tokio::time::sleep(Duration::from_millis(3)).await;
            push(&*q2, "thin", n).await;
        }
    });

    let total = 200 + thin_total as usize;
    let drain = tokio::spawn(drain_counting(q, total, 4));
    thin_pusher.await.unwrap();
    let counts = drain.await.unwrap();

    assert_eq!(counts.values().sum::<usize>(), total);
    assert_eq!(
        counts.get("thin").copied().unwrap_or(0),
        thin_total as usize
    );
    assert_eq!(counts.get("thick_a").copied().unwrap_or(0), 100);
    assert_eq!(counts.get("thick_b").copied().unwrap_or(0), 100);
}
