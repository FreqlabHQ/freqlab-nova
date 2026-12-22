//! A value that only its creating thread may touch, inside `Send + Sync` plugin objects.

use std::mem::ManuallyDrop;
use std::thread::{self, ThreadId};

/// Holds a main-thread-only value (a hosted plugin's instance is `!Send`: its thread is
/// the plugin's main thread) in state a plugin shares between its extensions, which must
/// be `Send + Sync` because some host calls (state save, GUI queries) may come from other
/// threads. Off its thread the value is unavailable, and callers fall back to cached
/// answers.
pub struct MainCell<T> {
    owner: ThreadId,
    value: ManuallyDrop<T>,
}

// SAFETY: the value is only reached through `get`, which checks the thread, and dropped
// on its thread (or leaked).
unsafe impl<T> Send for MainCell<T> {}
// SAFETY: as above; shared references never reach the value off its thread.
unsafe impl<T> Sync for MainCell<T> {}

/// Shows the owning thread only: the value may not be read off it, nor be `Debug`.
impl<T> std::fmt::Debug for MainCell<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MainCell")
            .field("owner", &self.owner)
            .finish_non_exhaustive()
    }
}

impl<T> MainCell<T> {
    /// Owned by the calling thread.
    pub fn new(value: T) -> Self {
        Self {
            owner: thread::current().id(),
            value: ManuallyDrop::new(value),
        }
    }

    fn is_owner(&self) -> bool {
        thread::current().id() == self.owner
    }

    /// The value, on its thread only.
    pub fn get(&self) -> Option<&T> {
        self.is_owner().then_some(&*self.value)
    }
}

impl<T> Drop for MainCell<T> {
    fn drop(&mut self) {
        if self.is_owner() {
            // SAFETY: dropped once, here, on its own thread.
            unsafe { ManuallyDrop::drop(&mut self.value) };
        } else {
            // A hosted plugin torn down off its main thread could crash in its own
            // destructor; leaking is the lesser harm (CLAP hosts destroy on the main
            // thread, so this is a host bug).
            log::error!("a main-thread value was dropped on another thread; leaking it");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::MainCell;

    #[test]
    fn the_value_is_only_reached_on_its_own_thread() {
        let cell = MainCell::new(7_u32);
        assert_eq!(cell.get(), Some(&7));
        std::thread::scope(|scope| {
            scope.spawn(|| assert_eq!(cell.get(), None));
        });
    }
}
