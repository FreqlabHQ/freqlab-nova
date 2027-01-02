//! A block's waiting time shared by every out-of-process plugin in one graph: a host that
//! runs several in series waits on all of them within one block, so each waits only for
//! what is left, not for a block's time of its own.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// The waiting time left to the out-of-process plugins in the current block. Start it
/// at each block; a processor waits no longer than what is left (and no longer than its
/// own deadline), and what it waited is taken off. Only waits count, not the time other
/// nodes take. Lock-free.
#[derive(Debug, Default)]
pub struct BlockBudget {
    /// Nanoseconds of waiting left; `u64::MAX` before the first block.
    left: AtomicU64,
}

impl BlockBudget {
    /// A budget no block has started.
    pub fn new() -> Self {
        Self {
            left: AtomicU64::new(u64::MAX),
        }
    }

    /// Starts a block with `time` to share (the audio thread, at the block's start).
    pub fn start(&self, time: Duration) {
        let nanos = u64::try_from(time.as_nanos()).unwrap_or(u64::MAX - 1);
        self.left.store(nanos.min(u64::MAX - 1), Ordering::Release);
    }

    /// What is left to wait in this block; `None` before the first block.
    pub fn remaining(&self) -> Option<Duration> {
        let left = self.left.load(Ordering::Acquire);
        (left != u64::MAX).then(|| Duration::from_nanos(left))
    }

    /// Takes a wait of `waited` off what is left.
    pub fn spend(&self, waited: Duration) {
        let waited = u64::try_from(waited.as_nanos()).unwrap_or(u64::MAX);
        let _ = self
            .left
            .try_update(Ordering::AcqRel, Ordering::Acquire, |left| {
                (left != u64::MAX).then(|| left.saturating_sub(waited))
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_are_taken_off_the_block_until_none_is_left() {
        let budget = BlockBudget::new();
        assert_eq!(budget.remaining(), None);
        budget.spend(Duration::from_millis(1));
        assert_eq!(budget.remaining(), None, "no block yet");
        budget.start(Duration::from_millis(5));
        budget.spend(Duration::from_millis(2));
        assert_eq!(budget.remaining(), Some(Duration::from_millis(3)));
        budget.spend(Duration::from_millis(9));
        assert_eq!(budget.remaining(), Some(Duration::ZERO));
        budget.start(Duration::from_millis(5));
        assert_eq!(
            budget.remaining(),
            Some(Duration::from_millis(5)),
            "a new block"
        );
    }
}
