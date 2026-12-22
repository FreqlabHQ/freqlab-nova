//! The processor's faults: the "panicked, now silent" latch, and the block it answered
//! with an error.

use std::any::Any;
use std::borrow::Cow;
use std::fmt::Display;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use nova_plugin_api::ProcessorFault;

use crate::guard::log_panic;

/// Remembers that a processor panicked, so the backend stops calling it.
///
/// A processor that panicked mid-block has broken invariants: calling it again is where
/// the second, worse failure comes from. Each backend keeps one latch beside its
/// processor, runs every real-time call into it through [`run`](Self::run), outputs
/// silence whenever the answer is not [`Outcome::Ran`], and calls [`rearm`](Self::rearm)
/// once it has built a new processor at activation.
///
/// The latch's state is a [`ProcessorFault`] the backend hands the plugin
/// ([`fault`](Self::fault), `PluginInstanceContext::processor_fault`), so the plugin's
/// editor can say the processor stopped, with the panic's text, and ask for the restart
/// that rebuilds it.
///
/// A processor that answers a block with an error has not panicked: it returned in order
/// and is called again for the next block. The backend passes each block's answer to
/// [`block_result`](Self::block_result), which says whether the block's outputs stand.
///
/// Reading and tripping are atomic operations and a tried lock, safe on the audio thread.
#[derive(Debug, Default)]
pub struct FaultLatch {
    fault: Arc<ProcessorFault>,
    /// The last block was answered with an error, which the log already says.
    failing: AtomicBool,
}

/// What [`FaultLatch::run`] did with the call.
#[derive(Debug, PartialEq, Eq)]
#[must_use = "the caller must silence its outputs unless the call ran"]
pub enum Outcome<R> {
    /// The call ran and returned this.
    Ran(R),
    /// The call panicked in this block: the outputs may hold part of a block.
    Panicked,
    /// An earlier call panicked, so this one was not made.
    Latched,
}

impl FaultLatch {
    /// An untripped latch.
    pub fn new() -> Self {
        Self::default()
    }

    /// The latch's state as the plugin reads it, for `PluginInstanceContext::processor_fault`.
    pub fn fault(&self) -> Arc<ProcessorFault> {
        self.fault.clone()
    }

    /// Whether a call has panicked since the last [`rearm`](Self::rearm).
    pub fn is_tripped(&self) -> bool {
        self.fault.is_tripped()
    }

    /// Lets calls through again. For activation, once the old processor is gone.
    /// `[non-realtime]`
    pub fn rearm(&self) {
        self.fault.clear();
        self.failing.store(false, Ordering::Release);
    }

    /// Runs `call` unless an earlier one panicked, and latches if this one does.
    /// `what` names the call in the log.
    pub fn run<R>(&self, what: &str, call: impl FnOnce() -> R) -> Outcome<R> {
        if self.is_tripped() {
            return Outcome::Latched;
        }
        match catch_unwind(AssertUnwindSafe(call)) {
            Ok(result) => Outcome::Ran(result),
            Err(payload) => {
                log_panic(what, payload.as_ref());
                nova_log::rterror!("{what}: outputting silence until the next activation");
                self.fault.trip(panic_text(payload));
                Outcome::Panicked
            }
        }
    }
}

impl FaultLatch {
    /// Takes the processor's answer for a block: its status, or `None` when it answered
    /// an error and the backend must output silence for the block.
    ///
    /// The outputs of a failed block hold part of a block at best, and whatever the host
    /// left in them at worst, so no backend plays them. The events the processor sent
    /// before it failed are still delivered: a gesture it ended stays ended. `what` names
    /// the backend in the log, which gets the error once per run of failed blocks, not
    /// once per block.
    pub fn block_result<R, E: Display>(&self, what: &str, result: Result<R, E>) -> Option<R> {
        match result {
            Ok(status) => {
                // A load first: the swap's read-modify-write only when a run of failed
                // blocks ends.
                if self.failing.load(Ordering::Relaxed)
                    && self.failing.swap(false, Ordering::AcqRel)
                {
                    nova_log::rtinfo!("{what}: the processor answers its blocks again");
                }
                Some(status)
            }
            Err(error) => {
                if !self.failing.swap(true, Ordering::AcqRel) {
                    nova_log::rterror!(
                        "{what}: the processor failed, outputting silence until it answers a \
                         block: {error}"
                    );
                }
                None
            }
        }
    }

    /// Whether the last block was answered with an error.
    pub fn is_failing(&self) -> bool {
        self.failing.load(Ordering::Acquire)
    }
}

/// A panic's text, moved out of its payload: nothing is allocated, so the audio thread
/// can keep it.
fn panic_text(payload: Box<dyn Any + Send>) -> Option<Cow<'static, str>> {
    match payload.downcast::<String>() {
        Ok(text) => Some(Cow::Owned(*text)),
        Err(payload) => payload
            .downcast_ref::<&'static str>()
            .map(|text| Cow::Borrowed(*text)),
    }
}

impl<R> Outcome<R> {
    /// The call's result, or `None` when the caller must output silence.
    pub fn ran(self) -> Option<R> {
        match self {
            Self::Ran(result) => Some(result),
            Self::Panicked | Self::Latched => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_panic_latches_and_later_calls_are_not_made() {
        let latch = FaultLatch::new();
        assert_eq!(latch.run("test", || 1), Outcome::Ran(1));
        assert_eq!(
            latch.run("test", || -> i32 { panic!("dsp") }),
            Outcome::Panicked
        );
        assert!(latch.is_tripped());

        let mut called = false;
        assert_eq!(latch.run("test", || called = true), Outcome::Latched);
        assert!(!called, "a panicked processor must not be called again");
    }

    #[test]
    fn rearming_lets_calls_through_again() {
        let latch = FaultLatch::new();
        let _ = latch.run("test", || panic!("dsp"));
        latch.rearm();
        assert_eq!(latch.run("test", || 2).ran(), Some(2));
    }

    #[test]
    fn the_plugin_reads_the_panic_and_the_rearm_through_the_fault() {
        let latch = FaultLatch::new();
        let fault = latch.fault();
        let _ = latch.run("test", || panic!("dsp at {}", 3));
        assert!(fault.is_tripped());
        assert_eq!(fault.message().as_deref(), Some("dsp at 3"));
        latch.rearm();
        assert!(!fault.is_tripped());
        assert_eq!(fault.message(), None);

        let _ = latch.run("test", || panic!("fixed text"));
        assert_eq!(fault.message().as_deref(), Some("fixed text"));
        latch.rearm();
        let _ = latch.run("test", || std::panic::panic_any(5_u8));
        assert!(fault.is_tripped());
        assert_eq!(fault.message(), None, "a payload that isn't text has none");
    }

    #[test]
    fn a_failed_block_is_silent_and_the_next_is_tried() {
        let latch = FaultLatch::new();
        assert_eq!(latch.block_result("test", Ok::<_, &str>(1)), Some(1));
        assert!(!latch.is_failing());

        assert_eq!(latch.block_result("test", Err::<i32, _>("dsp")), None);
        assert_eq!(latch.block_result("test", Err::<i32, _>("dsp")), None);
        assert!(latch.is_failing());
        assert!(!latch.is_tripped(), "an error is not a panic");

        assert_eq!(latch.block_result("test", Ok::<_, &str>(2)), Some(2));
        assert!(!latch.is_failing());
    }

    #[test]
    fn rearming_ends_a_run_of_failed_blocks() {
        let latch = FaultLatch::new();
        assert_eq!(latch.block_result("test", Err::<i32, _>("dsp")), None);
        latch.rearm();
        assert!(!latch.is_failing());
    }
}
