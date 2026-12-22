use std::borrow::Cow;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

/// The backend's latch for a processor that panicked and is no longer called, with the
/// panic's text.
///
/// The backend makes one per instance, passes it in [`PluginInstanceContext`] and trips it
/// from whichever thread caught the panic. It outputs silence until the processor is rebuilt
/// at the next activation, then clears it. The plugin reads it to tell the user (an editor's
/// banner) and asks for that restart with [`HostLifecycle::request_restart`].
///
/// [`PluginInstanceContext`]: crate::PluginInstanceContext
/// [`HostLifecycle::request_restart`]: crate::HostLifecycle::request_restart
#[derive(Debug, Default)]
pub struct ProcessorFault {
    tripped: AtomicBool,
    /// Bumped each time it trips or clears, for readers that poll for changes.
    generation: AtomicU32,
    message: Mutex<Option<Cow<'static, str>>>,
}

impl ProcessorFault {
    /// Not tripped.
    pub const fn new() -> Self {
        Self {
            tripped: AtomicBool::new(false),
            generation: AtomicU32::new(0),
            message: Mutex::new(None),
        }
    }

    /// Records a panic with its text, when it had one. The text is kept unless a reader
    /// holds it at that moment (the log has it either way). True when this trip was the
    /// first since the last [`clear`](Self::clear). `[realtime-safe & thread-safe]`: no
    /// allocation, and the lock is only tried.
    pub fn trip(&self, message: Option<Cow<'static, str>>) -> bool {
        if self.tripped.load(Ordering::Acquire) {
            return false;
        }
        if let Ok(mut slot) = self.message.try_lock() {
            *slot = message;
        }
        let first = !self.tripped.swap(true, Ordering::AcqRel);
        if first {
            self.generation.fetch_add(1, Ordering::AcqRel);
        }
        first
    }

    /// Forgets the fault: the processor that panicked is gone. `[non-realtime]`
    pub fn clear(&self) {
        if self.tripped.swap(false, Ordering::AcqRel) {
            *self
                .message
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
            self.generation.fetch_add(1, Ordering::AcqRel);
        }
    }

    /// Whether the processor panicked since it was last built. `[realtime-safe & thread-safe]`
    pub fn is_tripped(&self) -> bool {
        self.tripped.load(Ordering::Acquire)
    }

    /// Changes each time the fault trips or clears. `[realtime-safe & thread-safe]`
    pub fn generation(&self) -> u32 {
        self.generation.load(Ordering::Acquire)
    }

    /// The panic's text while tripped, when it had one. `[non-realtime & thread-safe]`
    pub fn message(&self) -> Option<String> {
        if !self.is_tripped() {
            return None;
        }
        self.message
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_deref()
            .map(str::to_owned)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_trip_keeps_its_text_until_cleared() {
        let fault = ProcessorFault::new();
        let before = fault.generation();
        assert!(fault.trip(Some(Cow::Borrowed("dsp"))));
        assert!(fault.is_tripped());
        assert_eq!(fault.message().as_deref(), Some("dsp"));
        assert_ne!(fault.generation(), before);

        let tripped = fault.generation();
        assert!(
            !fault.trip(Some(Cow::Borrowed("later"))),
            "the first stands"
        );
        assert_eq!(fault.message().as_deref(), Some("dsp"));
        assert_eq!(fault.generation(), tripped);

        fault.clear();
        assert!(!fault.is_tripped());
        assert_eq!(fault.message(), None);
        assert_ne!(fault.generation(), tripped);
        let cleared = fault.generation();
        fault.clear();
        assert_eq!(
            fault.generation(),
            cleared,
            "clearing twice changes nothing"
        );
    }

    #[test]
    fn a_panic_without_text_trips_with_none() {
        let fault = ProcessorFault::new();
        assert!(fault.trip(None));
        assert!(fault.is_tripped());
        assert_eq!(fault.message(), None);
    }
}
