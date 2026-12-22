//! Taking a lock the audio thread also takes, from any other thread.

use std::time::Duration;

use parking_lot::{Mutex, MutexGuard};

/// How long a waiter sleeps between tries: a fraction of the shortest block.
const RETRY: Duration = Duration::from_micros(50);

/// Locks state the render shares, from any thread but the render's, without ever parking
/// on the mutex.
///
/// A parked waiter makes the render's unlock wake it: a syscall on the audio thread
/// (`pthread_cond_signal`, and the allocation of parking_lot's wait table the first time).
/// While a render holds the lock this thread sleeps a little and tries again, so the
/// render's unlock never has a waiter. The render itself only ever `try_lock`s.
pub fn lock_beside_render<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    loop {
        if let Some(guard) = mutex.try_lock() {
            return guard;
        }
        std::thread::sleep(RETRY);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn a_held_lock_is_waited_for_and_then_taken() {
        let mutex = Arc::new(Mutex::new(0));
        let held = mutex.lock();
        let taken = Arc::new(AtomicBool::new(false));
        let waiter = {
            let (mutex, taken) = (mutex.clone(), taken.clone());
            std::thread::spawn(move || {
                *lock_beside_render(&mutex) += 1;
                taken.store(true, Ordering::Release);
            })
        };
        std::thread::sleep(Duration::from_millis(5));
        assert!(!taken.load(Ordering::Acquire), "taken while held");
        drop(held);
        waiter.join().unwrap();
        assert_eq!(*mutex.lock(), 1);
    }
}
