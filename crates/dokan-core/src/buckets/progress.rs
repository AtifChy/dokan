use std::{
    mem::{Discriminant, discriminant},
    sync::Arc,
    time::{Duration, Instant},
};

const UPDATE_INTERVAL: Duration = Duration::from_millis(100);

/// Live clone and refresh observations for terminal rendering without core display text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BucketEvent {
    /// Clone transport is about to start, before the first transfer callback.
    Connecting,
    /// Receiving pack data from the remote repository.
    Receiving {
        received: usize,
        total: usize,
        bytes: u64,
    },
    /// Indexing received pack data into the local object database.
    Indexing { indexed: usize, total: usize },
    /// Resolving deltas between received objects.
    Deltas { resolved: usize, total: usize },
    /// Validating fetched entries before checkout publication begins.
    Validating {
        entries: usize,
        bytes: u64,
        complete: bool,
    },
    /// Writing working tree files from the cloned tree.
    Checkout { completed: usize, total: usize },
}

/// Optional synchronous clone callback. Return promptly without blocking or panicking.
/// Intermediate snapshots are throttled to 100 ms, with phase boundaries preserved.
pub type BucketObserver = Arc<dyn Fn(BucketEvent) + Send + Sync>;

#[derive(Default)]
pub(super) struct BucketProgress {
    last: Option<(Instant, Discriminant<BucketEvent>)>,
    complete: bool,
    zero_checkout: bool,
}

impl BucketProgress {
    /// Admit initial, phase-change and final snapshots before caller formatting.
    pub(super) fn ready(&mut self, now: Instant, event: BucketEvent) -> bool {
        let phase = discriminant(&event);
        let changed = self.last.is_none_or(|(_, previous)| previous != phase);
        let (worked, total) = match event {
            BucketEvent::Connecting => (0, 0),
            BucketEvent::Receiving {
                received, total, ..
            } => (received, total),
            BucketEvent::Indexing { indexed, total } => (indexed, total),
            BucketEvent::Deltas { resolved, total } => (resolved, total),
            BucketEvent::Checkout { completed, total } => (completed, total),
            BucketEvent::Validating {
                entries, complete, ..
            } => (
                entries,
                if complete {
                    entries
                } else {
                    entries.saturating_add(1)
                },
            ),
        };
        let complete = worked == total
            && (total > 0
                || matches!(
                    event,
                    BucketEvent::Checkout { .. } | BucketEvent::Validating { complete: true, .. }
                ));
        let total_discovered = !changed
            && self.zero_checkout
            && matches!(event, BucketEvent::Checkout { total, .. } if total > 0);
        if changed
            || total_discovered
            || (!self.complete
                && (complete
                    || self
                        .last
                        .is_none_or(|(last, _)| now.duration_since(last) >= UPDATE_INTERVAL)))
        {
            self.last = Some((now, phase));
            self.complete = complete;
            self.zero_checkout = matches!(event, BucketEvent::Checkout { total: 0, .. });
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Dense updates stay bounded while phase changes and final counts arrive immediately.
    #[test]
    fn snapshots_preserve_boundaries_without_per_entry_callbacks() {
        let start = Instant::now();
        let mut progress = BucketProgress::default();
        let checkout = |completed| BucketEvent::Checkout {
            completed,
            total: 10_000,
        };
        assert!(progress.ready(start, checkout(0)));
        for completed in 1..10_000 {
            assert!(!progress.ready(start + Duration::from_millis(99), checkout(completed)));
        }
        assert!(progress.ready(start + UPDATE_INTERVAL, checkout(9_999)));
        assert!(progress.ready(start + UPDATE_INTERVAL, checkout(10_000)));
        assert!(!progress.ready(start + UPDATE_INTERVAL * 2, checkout(10_000)));

        assert!(progress.ready(
            start + UPDATE_INTERVAL * 2,
            BucketEvent::Indexing {
                indexed: 1,
                total: 2
            }
        ));
        assert!(progress.ready(
            start + UPDATE_INTERVAL * 2,
            BucketEvent::Indexing {
                indexed: 2,
                total: 2
            }
        ));
        assert!(progress.ready(
            start + UPDATE_INTERVAL * 2,
            BucketEvent::Deltas {
                resolved: 0,
                total: 2
            }
        ));
    }

    /// Empty checkouts complete once, while unknown receiving totals keep updating.
    #[test]
    fn empty_and_unknown_totals_do_not_repeat_completion() {
        let start = Instant::now();
        let mut progress = BucketProgress::default();
        let receiving = BucketEvent::Receiving {
            received: 0,
            total: 0,
            bytes: 10,
        };
        assert!(progress.ready(start, receiving));
        assert!(progress.ready(start + UPDATE_INTERVAL, receiving));
        let empty = BucketEvent::Checkout {
            completed: 0,
            total: 0,
        };
        assert!(progress.ready(start + UPDATE_INTERVAL, empty));
        assert!(!progress.ready(start + UPDATE_INTERVAL * 2, empty));
    }

    /// Checkout progress resumes when libgit2 emits known totals after pre-checkout diff scans.
    #[test]
    fn checkout_progress_resumes_after_zero_total_diff_callbacks() {
        let start = Instant::now();
        let mut progress = BucketProgress::default();
        let zero = BucketEvent::Checkout {
            completed: 0,
            total: 0,
        };
        assert!(progress.ready(start, zero));
        assert!(!progress.ready(start + Duration::from_millis(10), zero));
        assert!(progress.ready(
            start + Duration::from_millis(20),
            BucketEvent::Checkout {
                completed: 0,
                total: 5,
            }
        ));
        assert!(!progress.ready(
            start + Duration::from_millis(99),
            BucketEvent::Checkout {
                completed: 1,
                total: 5,
            }
        ));
        assert!(progress.ready(
            start + Duration::from_millis(100),
            BucketEvent::Checkout {
                completed: 5,
                total: 5,
            }
        ));
        assert!(!progress.ready(
            start + UPDATE_INTERVAL * 2,
            BucketEvent::Checkout {
                completed: 5,
                total: 5,
            }
        ));
    }
}
