//! Moving a prepared, heap-allocated value to the audio thread and the value it replaces
//! back, so the audio thread neither allocates nor frees.

use std::ptr;
use std::sync::atomic::Ordering;

use crate::primitives::AtomicPtr;

/// One slot holding an optional `Box<T>`, exchanged atomically. Whoever swaps a box out
/// owns it. Every call is lock-free and never allocates; only dropping a box taken out
/// frees, and that is the caller's choice of thread.
pub struct BoxSlot<T> {
    ptr: AtomicPtr<T>,
}

// SAFETY: the slot owns at most one `Box<T>`, which moves to whichever thread takes it.
unsafe impl<T: Send> Send for BoxSlot<T> {}
// SAFETY: as above; every access to the pointer is a single atomic operation, and AcqRel
// makes the box's contents visible to the thread that takes it.
unsafe impl<T: Send> Sync for BoxSlot<T> {}

impl<T> BoxSlot<T> {
    /// An empty slot.
    pub fn new() -> Self {
        Self {
            ptr: AtomicPtr::new(ptr::null_mut()),
        }
    }

    /// Puts `value` in (or empties the slot for `None`) and returns what was there.
    pub fn swap(&self, value: Option<Box<T>>) -> Option<Box<T>> {
        let new = value.map_or(ptr::null_mut(), Box::into_raw);
        let old = self.ptr.swap(new, Ordering::AcqRel);
        // SAFETY: every non-null pointer in the slot came from `Box::into_raw` and is owned
        // by the slot alone; the swap moved that ownership to us.
        (!old.is_null()).then(|| unsafe { Box::from_raw(old) })
    }

    /// Takes the value out, if any. An empty slot (the audio thread's usual poll) answers
    /// from a load, without the swap's read-modify-write of a line the other side writes.
    pub fn take(&self) -> Option<Box<T>> {
        if self.ptr.load(Ordering::Relaxed).is_null() {
            return None;
        }
        self.swap(None)
    }

    /// Puts `value` in only if the slot is empty; hands it back otherwise.
    ///
    /// # Errors
    ///
    /// `value` itself, when the slot already holds one.
    pub fn put_if_empty(&self, value: Box<T>) -> Result<(), Box<T>> {
        let raw = Box::into_raw(value);
        match self
            .ptr
            .compare_exchange(ptr::null_mut(), raw, Ordering::AcqRel, Ordering::Acquire)
        {
            Ok(_) => Ok(()),
            // SAFETY: the exchange failed, so `raw` was never published and is still ours.
            Err(_) => Err(unsafe { Box::from_raw(raw) }),
        }
    }

    /// Whether the slot is empty (a snapshot).
    pub fn is_empty(&self) -> bool {
        self.ptr.load(Ordering::Acquire).is_null()
    }
}

impl<T> Default for BoxSlot<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> Drop for BoxSlot<T> {
    fn drop(&mut self) {
        drop(self.take());
    }
}

impl<T> std::fmt::Debug for BoxSlot<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BoxSlot")
            .field("empty", &self.is_empty())
            .finish()
    }
}

/// A latest-value hand-off from a preparing thread (the main thread or a worker) to the
/// audio thread, with a return slot so the value it replaces is freed off the audio
/// thread.
///
/// - [`publish`](Self::publish) (preparing side) replaces the pending value, freeing one
///   the audio thread never took, and frees anything the audio thread returned.
/// - [`take`](Self::take) (audio thread) takes the pending value, if any.
/// - [`retire`](Self::retire) (audio thread) hands a finished value back; when the return
///   slot is still full the caller keeps the value and retries next block.
/// - [`collect`](Self::collect) (preparing side) frees what was returned.
///
/// Only the latest published value matters: a value published before the audio thread
/// took the previous one replaces it. For values that must all arrive, in order, use a
/// queue ([`SpscRing`](crate::SpscRing)).
pub struct Handoff<T> {
    incoming: BoxSlot<T>,
    retired: BoxSlot<T>,
}

impl<T> Handoff<T> {
    /// Both slots empty.
    pub fn new() -> Self {
        Self {
            incoming: BoxSlot::new(),
            retired: BoxSlot::new(),
        }
    }

    /// `[main-thread or worker]` Makes `value` the pending one. Frees a pending value the
    /// audio thread never took and anything it returned.
    pub fn publish(&self, value: Box<T>) {
        drop(self.incoming.swap(Some(value)));
        self.collect();
    }

    /// `[main-thread or worker]` Frees the value the audio thread handed back; returns
    /// whether there was one.
    pub fn collect(&self) -> bool {
        self.retired.take().is_some()
    }

    /// Whether a published value hasn't been taken yet or a retired one hasn't been
    /// collected (a snapshot).
    pub fn in_flight(&self) -> bool {
        !self.incoming.is_empty() || !self.retired.is_empty()
    }

    /// `[main-thread or worker]` Frees a value published but never taken.
    pub fn clear_pending(&self) {
        drop(self.incoming.take());
    }

    /// `[audio-thread]` The pending value, if any. Never allocates or frees.
    pub fn take(&self) -> Option<Box<T>> {
        self.incoming.take()
    }

    /// `[audio-thread]` Hands `value` back to be freed by the preparing side. Never
    /// allocates or frees: when the return slot is still full, `value` comes back.
    ///
    /// # Errors
    ///
    /// `value` itself, when the preparing side hasn't collected the last one yet: keep
    /// it and retire it in a later block.
    pub fn retire(&self, value: Box<T>) -> Result<(), Box<T>> {
        self.retired.put_if_empty(value)
    }
}

impl<T> Default for Handoff<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> std::fmt::Debug for Handoff<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Handoff")
            .field("incoming", &self.incoming)
            .field("retired", &self.retired)
            .finish()
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn values_flow_to_the_audio_side_and_back() {
        let handoff = Handoff::new();
        assert!(handoff.take().is_none());
        handoff.publish(Box::new(1_u32));
        // A newer value replaces one the audio thread hasn't taken.
        handoff.publish(Box::new(2_u32));
        let value = handoff.take().expect("published");
        assert_eq!(*value, 2);
        assert!(handoff.take().is_none());
        // Retire, then the return slot is full until the preparing side collects.
        assert!(handoff.retire(value).is_ok());
        let kept = handoff
            .retire(Box::new(3_u32))
            .expect_err("slot full: caller keeps it");
        assert!(handoff.collect());
        assert!(!handoff.collect());
        assert!(handoff.retire(kept).is_ok());
    }

    #[test]
    fn nothing_leaks_or_is_freed_twice() {
        let marker = Arc::new(());
        let handoff = Handoff::new();
        handoff.publish(Box::new(marker.clone()));
        handoff.publish(Box::new(marker.clone()));
        assert_eq!(
            Arc::strong_count(&marker),
            2,
            "the replaced value was freed"
        );
        let taken = handoff.take().unwrap();
        handoff.retire(taken).unwrap();
        handoff.publish(Box::new(marker.clone()));
        assert_eq!(
            Arc::strong_count(&marker),
            2,
            "publishing collected the retired one"
        );
        handoff.clear_pending();
        assert_eq!(Arc::strong_count(&marker), 1);
        handoff.publish(Box::new(marker.clone()));
        handoff.retire(Box::new(marker.clone())).unwrap();
        drop(handoff);
        assert_eq!(Arc::strong_count(&marker), 1, "both slots freed on drop");
    }

    #[test]
    fn a_value_published_on_one_thread_is_taken_whole_on_another() {
        let handoff = Arc::new(Handoff::<Vec<u32>>::new());
        let rounds = if cfg!(miri) { 20 } else { 2_000 };
        let audio = {
            let handoff = handoff.clone();
            std::thread::spawn(move || {
                let mut seen = 0;
                let mut kept: Option<Box<Vec<u32>>> = None;
                while seen < rounds {
                    if let Some(old) = kept.take() {
                        kept = handoff.retire(old).err();
                    }
                    if kept.is_none()
                        && let Some(value) = handoff.take()
                    {
                        assert!(value.iter().all(|&x| x == value[0]), "torn value");
                        seen = value[0] + 1;
                        kept = Some(value);
                    }
                    std::thread::yield_now();
                }
            })
        };
        let mut next = 0;
        while !audio.is_finished() {
            handoff.publish(Box::new(vec![next.min(rounds - 1); 16]));
            next += 1;
            std::thread::yield_now();
        }
        audio.join().unwrap();
    }
}
