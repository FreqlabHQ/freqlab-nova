//! Handing a shared value to the audio thread, which must not be the one to free the value
//! it stops using.

use std::ops::Deref;
use std::sync::Arc;

use nova_sync::Handoff;

/// A shared value on its way to the audio thread, and the one it replaces on its way back
/// to be freed.
///
/// The audio thread keeps its own `Arc` of what it reads every block ([`Held`]). Another
/// thread replaces the value with [`offer`](Self::offer); the audio thread starts using it
/// at its next [`Held::refresh`], without a lock, and never drops the last reference to
/// the old one.
#[derive(Debug)]
pub struct ArcHandoff<T> {
    slots: Handoff<Arc<T>>,
}

impl<T> ArcHandoff<T> {
    /// An empty hand-off, with no offer waiting.
    pub fn new() -> Self {
        Self {
            slots: Handoff::new(),
        }
    }

    /// Offers `value` to the audio thread, in place of an offer it has not taken yet, and
    /// frees what it stopped using. `[non-realtime]`
    pub fn offer(&self, value: Arc<T>) {
        self.slots.publish(Box::new(value));
    }

    /// Frees what the audio thread stopped using. `[non-realtime]`
    pub fn collect(&self) {
        self.slots.collect();
    }
}

impl<T> Default for ArcHandoff<T> {
    fn default() -> Self {
        Self::new()
    }
}

/// The audio thread's reference to a value replaced through an [`ArcHandoff`].
#[derive(Debug)]
pub struct Held<T> {
    current: Arc<T>,
    /// The value last replaced, while the hand-off's return slot was still full.
    #[expect(
        clippy::redundant_allocation,
        reason = "the box an offer arrived in, kept to carry the old value back"
    )]
    returning: Option<Box<Arc<T>>>,
}

impl<T> Held<T> {
    /// The audio thread's reference, starting at `current`.
    pub fn new(current: Arc<T>) -> Self {
        Self {
            current,
            returning: None,
        }
    }

    /// Starts using the value offered since the last call, if any; answers whether it
    /// changed. Never allocates or frees: the old value goes back through `handoff`, and
    /// while the one before it has not been collected the offer waits for a later call.
    /// `[realtime-safe]`, one audio thread.
    pub fn refresh(&mut self, handoff: &ArcHandoff<T>) -> bool {
        if let Some(old) = self.returning.take() {
            self.returning = handoff.slots.retire(old).err();
            if self.returning.is_some() {
                return false;
            }
        }
        let Some(mut offered) = handoff.slots.take() else {
            return false;
        };
        // The box that carried the new value carries the old one back.
        std::mem::swap(&mut *offered, &mut self.current);
        self.returning = handoff.slots.retire(offered).err();
        true
    }
}

impl<T> Deref for Held<T> {
    type Target = Arc<T>;

    fn deref(&self) -> &Arc<T> {
        &self.current
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_offer_reaches_the_audio_side_at_its_next_refresh() {
        let handoff = ArcHandoff::new();
        let mut held = Held::new(Arc::new(1));
        assert!(!held.refresh(&handoff));
        handoff.offer(Arc::new(2));
        assert_eq!(**held, 1, "not before the audio thread asks");
        assert!(held.refresh(&handoff));
        assert_eq!(**held, 2);
        assert!(!held.refresh(&handoff));
    }

    #[test]
    fn the_latest_offer_replaces_one_not_taken() {
        let handoff = ArcHandoff::new();
        let mut held = Held::new(Arc::new(1));
        handoff.offer(Arc::new(2));
        handoff.offer(Arc::new(3));
        assert!(held.refresh(&handoff));
        assert_eq!(**held, 3);
    }

    #[test]
    fn the_audio_side_never_drops_the_last_reference() {
        let handoff = ArcHandoff::new();
        let first = Arc::new(1);
        let watch = Arc::downgrade(&first);
        let mut held = Held::new(first);
        handoff.offer(Arc::new(2));
        assert!(held.refresh(&handoff));
        assert!(watch.upgrade().is_some(), "freed by the refresh");
        handoff.collect();
        assert!(watch.upgrade().is_none());
    }

    #[test]
    fn offers_racing_refreshes_arrive_whole_and_nothing_leaks() {
        let marker = Arc::new(());
        let handoff = Arc::new(ArcHandoff::new());
        let rounds = if cfg!(miri) { 20 } else { 2_000 };
        let audio = {
            let handoff = handoff.clone();
            let first = Arc::new((0, marker.clone()));
            std::thread::spawn(move || {
                let mut held = Held::new(first);
                while held.0 < rounds - 1 {
                    held.refresh(&handoff);
                    std::thread::yield_now();
                }
                held
            })
        };
        for round in 1..rounds {
            handoff.offer(Arc::new((round, marker.clone())));
            std::thread::yield_now();
        }
        let held = audio.join().unwrap();
        assert_eq!(held.0, rounds - 1, "the last offer is the one in use");
        drop(held);
        drop(handoff);
        assert_eq!(Arc::strong_count(&marker), 1);
    }
}
