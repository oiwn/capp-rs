//! Helpers shared by the database-backed queues (Turso, SurrealDB).

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::TaskQueueError;

/// Row state: waiting to be popped.
pub(crate) const STATE_QUEUED: &str = "queued";
/// Row state: popped by a worker, not yet acked.
pub(crate) const STATE_IN_FLIGHT: &str = "in_flight";
/// Row state: acked and kept for the retention window.
pub(crate) const STATE_DONE: &str = "done";
/// Row state: nacked (terminal, the database equivalent of a DLQ).
pub(crate) const STATE_FAILED: &str = "failed";

/// Default prefix for table names.
pub(crate) const DEFAULT_TABLE_PREFIX: &str = "capp_";

/// Table prefixes are spliced into SQL, so only allow identifier characters.
pub(crate) fn validate_prefix(prefix: &str) -> Result<(), TaskQueueError> {
    let valid = prefix
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !prefix.starts_with(|c: char| c.is_ascii_digit());
    if valid {
        Ok(())
    } else {
        Err(TaskQueueError::QueueError(format!(
            "invalid table prefix {prefix:?}: use ASCII letters, digits and \
             underscores, not starting with a digit"
        )))
    }
}

pub(crate) fn unix_millis(t: SystemTime) -> i64 {
    t.duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

pub(crate) fn now_millis() -> i64 {
    unix_millis(SystemTime::now())
}

/// Cutoff (unix ms) for purging `done` rows older than `retention`.
pub(crate) fn retention_cutoff(retention: Duration) -> i64 {
    let retention = i64::try_from(retention.as_millis()).unwrap_or(i64::MAX);
    now_millis().saturating_sub(retention)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefix_validation() {
        assert!(validate_prefix("capp_").is_ok());
        assert!(validate_prefix("").is_ok());
        assert!(validate_prefix("crawl2_").is_ok());
        assert!(validate_prefix("1bad").is_err());
        assert!(validate_prefix("bad;drop").is_err());
        assert!(validate_prefix("bad-name").is_err());
    }

    #[test]
    fn millis_roundtrip() {
        assert_eq!(unix_millis(UNIX_EPOCH + Duration::from_millis(42)), 42);
        assert!(retention_cutoff(Duration::from_secs(1)) < now_millis());
    }
}
