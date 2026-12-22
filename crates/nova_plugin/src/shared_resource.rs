//! One instance of something big shared by every plugin instance in the process, alive
//! while any of them uses it.

use std::sync::{Arc, Weak};

use parking_lot::Mutex;

/// A lazily built value shared by every plugin instance that holds it, freed when the last
/// holder drops it and built again by the next. For wavetables, sample libraries or lookup
/// tables that would be wasteful to build per instance, and that shouldn't outlive the last
/// instance (a `static` with `OnceLock` never frees). Keep it in a `static`:
///
/// ```
/// use nova_plugin::SharedResource;
/// static TABLES: SharedResource<Vec<f32>> = SharedResource::new();
/// let tables = TABLES.get_or_init(|| vec![0.0; 4096]); // an Arc<Vec<f32>>
/// assert!(std::sync::Arc::ptr_eq(&tables, &TABLES.get_or_init(Vec::new)));
/// ```
///
/// `get_or_init` locks: call it in `Dsp::new` or on the main thread, never in `process`,
/// and keep the `Arc` in the DSP.
pub struct SharedResource<T> {
    slot: Mutex<Weak<T>>,
}

impl<T> std::fmt::Debug for SharedResource<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // `None` while another thread builds the value: formatting never waits for it.
        let in_use = self.slot.try_lock().map(|slot| slot.strong_count() > 0);
        f.debug_struct("SharedResource")
            .field("in_use", &in_use)
            .finish_non_exhaustive()
    }
}

impl<T> SharedResource<T> {
    /// An empty resource; the value is built by the first [`get_or_init`](Self::get_or_init).
    pub const fn new() -> Self {
        Self {
            slot: Mutex::new(Weak::new()),
        }
    }

    /// The shared value, built with `init` if no holder has it now. `init` runs with the
    /// lock held, so two instances starting together build it once. A panic in `init`
    /// releases the lock: later instances can still build the value.
    pub fn get_or_init(&self, init: impl FnOnce() -> T) -> Arc<T> {
        let mut slot = self.slot.lock();
        if let Some(value) = slot.upgrade() {
            return value;
        }
        let value = Arc::new(init());
        *slot = Arc::downgrade(&value);
        value
    }

    /// The shared value if some holder has it now.
    pub fn get(&self) -> Option<Arc<T>> {
        self.slot.lock().upgrade()
    }

    /// How many holders have it now.
    pub fn holders(&self) -> usize {
        self.slot.lock().strong_count()
    }
}

impl<T> Default for SharedResource<T> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    static BUILT: AtomicU32 = AtomicU32::new(0);
    static TABLE: SharedResource<Vec<u32>> = SharedResource::new();

    fn build() -> Vec<u32> {
        BUILT.fetch_add(1, Ordering::SeqCst);
        vec![1, 2, 3]
    }

    #[test]
    fn built_once_shared_and_freed_with_the_last_holder() {
        assert!(TABLE.get().is_none());
        let a = TABLE.get_or_init(build);
        let b = TABLE.get_or_init(build);
        assert!(Arc::ptr_eq(&a, &b));
        assert_eq!(BUILT.load(Ordering::SeqCst), 1);
        assert_eq!(TABLE.holders(), 2);
        drop(a);
        assert!(TABLE.get().is_some(), "b still holds it");
        drop(b);
        assert!(TABLE.get().is_none(), "freed with the last holder");
        assert_eq!(TABLE.holders(), 0);
        // Built again by the next one, from threads at once: still once.
        let threads: Vec<_> = (0..4)
            .map(|_| std::thread::spawn(|| TABLE.get_or_init(build)))
            .collect();
        let held: Vec<Arc<Vec<u32>>> = threads.into_iter().map(|t| t.join().unwrap()).collect();
        assert_eq!(BUILT.load(Ordering::SeqCst), 2);
        assert!(held.windows(2).all(|pair| Arc::ptr_eq(&pair[0], &pair[1])));
    }
}
