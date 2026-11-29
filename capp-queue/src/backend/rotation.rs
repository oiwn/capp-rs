//! Tag rotation shared by the round-robin backends.
//!
//! Pops scan forward from a cursor across all known tags, skipping any tag
//! whose sub-queue is currently empty, and stop at the first tag with a
//! queued task. A tag is never dropped from rotation just because it's
//! momentarily empty — it's checked again on every subsequent pop. This keeps
//! one busy tag from starving others, even when tags refill at very different
//! rates.

use std::collections::HashSet;

#[derive(Debug, Default)]
pub(crate) struct RotationState {
    active: Vec<String>,
    cursor: usize,
    present: HashSet<String>,
}

impl RotationState {
    /// Build a rotation from already-known tags (deduplicated and sorted so the
    /// order is deterministic across restarts).
    pub(crate) fn from_tags(tags: impl IntoIterator<Item = String>) -> Self {
        let mut state = Self::default();
        let mut tags: Vec<String> = tags.into_iter().collect();
        tags.sort();
        for tag in tags {
            state.ensure(&tag);
        }
        state
    }

    /// Add `tag` to the end of the rotation if it is not known yet.
    pub(crate) fn ensure(&mut self, tag: &str) {
        if self.present.insert(tag.to_string()) {
            self.active.push(tag.to_string());
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.active.is_empty()
    }

    /// Tags in scan order, starting at the cursor, paired with their index.
    pub(crate) fn scan(&self) -> Vec<(usize, String)> {
        let n = self.active.len();
        (0..n)
            .map(|step| {
                let idx = (self.cursor + step) % n;
                (idx, self.active[idx].clone())
            })
            .collect()
    }

    /// Record that the tag at `idx` was served; the next scan starts after it.
    pub(crate) fn advance_past(&mut self, idx: usize) {
        let n = self.active.len();
        if n > 0 {
            self.cursor = (idx + 1) % n;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_starts_at_cursor_and_wraps() {
        let mut state = RotationState::from_tags(["b".into(), "a".into()]);
        state.ensure("c");
        state.ensure("a");
        let order: Vec<String> = state.scan().into_iter().map(|(_, t)| t).collect();
        assert_eq!(order, ["a", "b", "c"]);

        state.advance_past(1);
        let order: Vec<String> = state.scan().into_iter().map(|(_, t)| t).collect();
        assert_eq!(order, ["c", "a", "b"]);
    }

    #[test]
    fn empty_rotation() {
        let mut state = RotationState::default();
        assert!(state.is_empty());
        assert!(state.scan().is_empty());
        state.advance_past(0);
    }
}
