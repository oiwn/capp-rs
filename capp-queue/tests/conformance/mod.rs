//! Backend-agnostic `TaskQueue` conformance suite.
//!
//! Each test crate (`conformance_<backend>.rs`) implements [`Backend`] for its
//! storage and expands [`fifo_suite!`] and/or [`rr_suite!`]. A backend value is
//! the durable storage (a temp dir, a database handle, …); `open()` builds a
//! fresh queue instance on top of it, which is how a process restart is
//! simulated.
#![allow(dead_code)]

pub mod fifo;
pub mod rr;

use std::future::Future;

use capp_queue::{HasTagKey, TaskQueue};
use serde::{Deserialize, Serialize};

/// Payload for FIFO suites.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Plain {
    pub n: u32,
}

/// Payload for round-robin suites; `site` is the tag.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Tagged {
    pub site: String,
    pub n: u32,
}

impl HasTagKey for Tagged {
    type TagValue = String;
    fn get_tag_value(&self) -> Self::TagValue {
        self.site.clone()
    }
}

pub trait Backend<D>: Sized + Send + Sync + 'static
where
    D: std::fmt::Debug
        + Clone
        + Serialize
        + serde::de::DeserializeOwned
        + Send
        + Sync
        + 'static,
{
    type Queue: TaskQueue<D> + Send + Sync + 'static;

    /// Whether a queue from a second `open()` sees what the first one wrote.
    /// `false` for the in-memory backend: restart cases then reuse the same
    /// instance.
    const PERSISTENT: bool = true;

    fn new() -> impl Future<Output = Self> + Send;
    fn open(&self) -> impl Future<Output = Self::Queue> + Send;
}

/// Expand the FIFO conformance cases for a backend type. Optional attributes
/// (e.g. `#[ignore = "..."]`) are applied to every generated test.
#[macro_export]
macro_rules! fifo_suite {
    ($backend:ty $(, #[$meta:meta])*) => {
        $crate::fifo_suite!(@cases $backend; [$(#[$meta])*];
            fifo_order,
            empty_pop,
            inflight_not_redelivered,
            ack_removes_task,
            nack_is_terminal,
            retry_push_requeues,
            set_updates_task,
            recover_after_restart,
            concurrent_poppers_no_duplicates
        );
    };
    (@cases $backend:ty; $attrs:tt; $($case:ident),* $(,)?) => {
        $( $crate::fifo_suite!(@one $backend; $attrs; $case); )*
    };
    (@one $backend:ty; [$(#[$meta:meta])*]; $case:ident) => {
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        $(#[$meta])*
        async fn $case() {
            $crate::conformance::fifo::$case::<$backend>().await;
        }
    };
}

/// Expand the round-robin conformance cases for a backend type.
#[macro_export]
macro_rules! rr_suite {
    ($backend:ty $(, #[$meta:meta])*) => {
        $crate::rr_suite!(@cases $backend; [$(#[$meta])*];
            pop_rotates_across_tags,
            pop_skips_unpushed_tags,
            drained_tag_is_skipped_not_evicted,
            refilled_tag_becomes_poppable_again,
            drained_tag_resumes_at_original_slot_not_tail,
            pop_drains_remaining_when_some_tags_empty,
            new_tag_joins_rotation_mid_run,
            refill_order_does_not_reshuffle_rotation,
            basic_contract,
            push_retry_clears_inflight,
            recover_inflight_restores_per_tag,
            restart_recovers_tag_list,
            concurrent_push_pop_fair,
            thin_tag_survives_interleaved_drain_under_concurrency
        );
    };
    (@cases $backend:ty; $attrs:tt; $($case:ident),* $(,)?) => {
        $( $crate::rr_suite!(@one $backend; $attrs; $case); )*
    };
    (@one $backend:ty; [$(#[$meta:meta])*]; $case:ident) => {
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        $(#[$meta])*
        async fn $case() {
            $crate::conformance::rr::$case::<$backend>().await;
        }
    };
}
