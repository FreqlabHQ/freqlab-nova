//! A bounded single-producer single-consumer queue split into two owned halves.
//!
//! Unlike [`SpscRing`](crate::SpscRing), the halves enforce the single producer and
//! consumer through `&mut self`, so there are no flags to take and a push or pop never
//! fails because of the other side. Use it when each side has a clear owner (the graph's
//! command and garbage queues: the audio thread pops commands and pushes garbage, the main
//! thread does the opposite, so everything is freed on the main thread).

use crate::primitives::Arc;
use crate::ring::Ring;

/// The sending half. `Send`, not `Clone`.
pub struct Producer<T> {
    ring: Arc<Ring<T>>,
}

/// The receiving half. `Send`, not `Clone`.
pub struct Consumer<T> {
    ring: Arc<Ring<T>>,
}

/// A queue holding at most `capacity` values (at least 1). Allocates once, here. Values
/// still queued when both halves are gone are dropped by whichever half goes last.
///
/// # Panics
///
/// When `capacity` rounded up to a power of two overflows `usize`.
pub fn channel<T: Send>(capacity: usize) -> (Producer<T>, Consumer<T>) {
    let ring = Arc::new(Ring::new(capacity));
    (Producer { ring: ring.clone() }, Consumer { ring })
}

impl<T: Send> Producer<T> {
    /// `[audio-thread]` safe. Queues `value`, or hands it back when the queue is full.
    ///
    /// # Errors
    ///
    /// `value` itself, when the queue is full.
    #[inline]
    pub fn push(&mut self, value: T) -> Result<(), T> {
        // SAFETY: `&mut self` on the only `Producer` makes this the only push, and pushes
        // on it are ordered by whatever moved the producer between threads.
        unsafe { self.ring.push(value) }
    }

    /// Room for this many more values (the consumer can only make more meanwhile).
    pub fn free_slots(&self) -> usize {
        self.ring.indices().capacity() - self.ring.indices().len()
    }

    /// The most values the queue holds at once.
    pub fn capacity(&self) -> usize {
        self.ring.indices().capacity()
    }
}

impl<T: Send> Consumer<T> {
    /// `[audio-thread]` safe (popping moves the value out; dropping it is the caller's
    /// business). The oldest queued value.
    #[inline]
    pub fn pop(&mut self) -> Option<T> {
        // SAFETY: as in `Producer::push`, for the only `Consumer`.
        unsafe { self.ring.pop() }
    }

    /// Values queued (the producer can only add more meanwhile).
    pub fn len(&self) -> usize {
        self.ring.indices().len()
    }

    /// Whether nothing is queued.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl<T> std::fmt::Debug for Producer<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Producer(..)")
    }
}

impl<T> std::fmt::Debug for Consumer<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Consumer(..)")
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    use super::*;

    #[test]
    fn values_come_out_in_order_and_a_full_queue_hands_the_value_back() {
        let (mut tx, mut rx) = channel::<Box<u32>>(2);
        assert!(tx.push(Box::new(1)).is_ok());
        assert!(tx.push(Box::new(2)).is_ok());
        assert_eq!(tx.free_slots(), 0);
        assert_eq!(tx.push(Box::new(3)).map_err(|value| *value), Err(3));
        assert_eq!(rx.pop().map(|value| *value), Some(1));
        assert!(tx.push(Box::new(3)).is_ok());
        assert_eq!(rx.len(), 2);
        assert_eq!(rx.pop().map(|value| *value), Some(2));
        assert_eq!(rx.pop().map(|value| *value), Some(3));
        assert!(rx.pop().is_none());
        assert!(rx.is_empty());
        assert_eq!(tx.capacity(), 2);
    }

    #[test]
    fn values_still_queued_are_dropped_with_the_queue() {
        let marker = Arc::new(());
        let (mut tx, rx) = channel(4);
        assert!(tx.push(marker.clone()).is_ok());
        assert!(tx.push(marker.clone()).is_ok());
        assert_eq!(Arc::strong_count(&marker), 3);
        drop(tx);
        assert_eq!(
            Arc::strong_count(&marker),
            3,
            "the consumer still holds them"
        );
        drop(rx);
        assert_eq!(Arc::strong_count(&marker), 1);
    }

    #[test]
    fn a_value_crosses_threads_intact() {
        let (mut tx, mut rx) = channel::<Vec<u32>>(8);
        let count = if cfg!(miri) { 100 } else { 1000 };
        let sender = std::thread::spawn(move || {
            for index in 0..count {
                let mut value = vec![index; 4];
                while let Err(back) = tx.push(value) {
                    value = back;
                    std::thread::yield_now();
                }
            }
        });
        let mut next = 0;
        while next < count {
            if let Some(value) = rx.pop() {
                assert_eq!(value, vec![next; 4]);
                next += 1;
            } else {
                std::thread::yield_now();
            }
        }
        sender.join().unwrap();
    }
}
