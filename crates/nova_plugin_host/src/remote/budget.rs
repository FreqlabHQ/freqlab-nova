//! A block's time shared by every out-of-process plugin in one graph: a host that runs
//! several in series waits on all of them within one block, so each waits only for what
//! is left of the block's time, not for a block's time of its own.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// When the current block's shared time runs out. Start it at each block; a processor
/// given it waits no later than that (and no longer than its own deadline). Lock-free.
#[derive(Debug, Default)]
pub struct BlockBudget {
    /// Nanoseconds after [`epoch`] the time runs out; 0 before the first block.
    until: AtomicU64,
}

/// The instant budgets count from.
fn epoch() -> Instant {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    *EPOCH.get_or_init(Instant::now)
}

impl BlockBudget {
    /// A budget no block has started.
    pub fn new() -> Self {
        Self::default()
    }

    /// Starts a block with `time` to share, from now (the audio thread, at the block's
    /// start).
    pub fn start(&self, time: Duration) {
        let until = epoch().elapsed().saturating_add(time);
        let nanos = u64::try_from(until.as_nanos()).unwrap_or(u64::MAX).max(1);
        self.until.store(nanos, Ordering::Release);
    }

    /// What is left of the block's time; `None` before the first block.
    pub fn remaining(&self) -> Option<Duration> {
        let until = self.until.load(Ordering::Acquire);
        (until != 0).then(|| Duration::from_nanos(until).saturating_sub(epoch().elapsed()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_block_shares_its_time_until_it_runs_out() {
        let budget = BlockBudget::new();
        assert_eq!(budget.remaining(), None);
        budget.start(Duration::from_millis(50));
        let left = budget.remaining().unwrap();
        assert!(left <= Duration::from_millis(50) && left > Duration::from_millis(30));
        budget.start(Duration::ZERO);
        assert_eq!(budget.remaining(), Some(Duration::ZERO));
    }
}
