//! The process-wide list of a backend's live instances, which its main-thread tick visits.

use std::sync::{Arc, Weak};

use parking_lot::Mutex;

/// The live instances of one backend in this process, each under a token of its own.
pub struct InstanceRegistry<I> {
    instances: Mutex<Vec<(u64, Weak<I>)>>,
    /// The list a visit walks, kept between visits so a tick allocates nothing.
    visiting: Mutex<Vec<Arc<I>>>,
}

impl<I> std::fmt::Debug for InstanceRegistry<I> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut debug = f.debug_struct("InstanceRegistry");
        // A tried lock: formatting must not wait on a register or a visit.
        if let Some(instances) = self.instances.try_lock() {
            debug.field("instances", &instances.len());
        }
        debug.finish_non_exhaustive()
    }
}

impl<I> InstanceRegistry<I> {
    /// An empty registry. `const`, for a backend's static.
    pub const fn new() -> Self {
        Self {
            instances: Mutex::new(Vec::new()),
            visiting: Mutex::new(Vec::new()),
        }
    }

    /// Adds an instance and, when it is the first, runs `first` before any other instance can
    /// register or leave: hosts open and close instances on any thread, and a tick started
    /// here can't be stopped by an instance that left just before. True when `first` ran.
    pub fn register(&self, token: u64, instance: &Arc<I>, first: impl FnOnce()) -> bool {
        let mut instances = self.instances.lock();
        instances.push((token, Arc::downgrade(instance)));
        let is_first = instances.len() == 1;
        if is_first {
            first();
        }
        is_first
    }

    /// Removes an instance and, when it was the last, runs `last` before another can register.
    /// True when `last` ran.
    pub fn unregister(&self, token: u64, last: impl FnOnce()) -> bool {
        let mut instances = self.instances.lock();
        let before = instances.len();
        instances.retain(|(known, _)| *known != token);
        let was_last = instances.is_empty() && before > 0;
        if was_last {
            last();
        }
        was_last
    }

    /// Whether no instance is registered. Takes the registry's lock.
    pub fn is_empty(&self) -> bool {
        self.instances.lock().is_empty()
    }

    /// The live instance registered under `token`.
    pub fn get(&self, token: u64) -> Option<Arc<I>> {
        self.instances
            .lock()
            .iter()
            .find(|(known, _)| *known == token)
            .and_then(|(_, instance)| instance.upgrade())
    }

    /// Runs `then` if no instance is registered, before another can be: a thread that serves
    /// the instances marks itself gone here, so an instance registering next starts a new one.
    /// True when it ran.
    pub fn when_empty(&self, then: impl FnOnce()) -> bool {
        let instances = self.instances.lock();
        if instances.is_empty() {
            then();
        }
        instances.is_empty()
    }

    /// Fills `live` with every live instance, for a thread that keeps its own list between
    /// visits.
    pub fn live_into(&self, live: &mut Vec<Arc<I>>) {
        live.clear();
        live.extend(
            self.instances
                .lock()
                .iter()
                .filter_map(|(_, instance)| instance.upgrade()),
        );
    }

    /// Calls `visit` with every live instance, holding no lock an instance's own registration
    /// needs: an instance may close, or another open, inside the call. For the main thread's
    /// tick: one visit at a time, and a visit started inside another sees no instances.
    pub fn for_each(&self, mut visit: impl FnMut(&Arc<I>)) {
        let Some(mut visiting) = self.visiting.try_lock() else {
            return;
        };
        visiting.extend(
            self.instances
                .lock()
                .iter()
                .filter_map(|(_, instance)| instance.upgrade()),
        );
        for instance in visiting.iter() {
            visit(instance);
        }
        visiting.clear();
    }
}

impl<I> Default for InstanceRegistry<I> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_instance_may_leave_the_registry_while_it_is_visited() {
        let registry = InstanceRegistry::new();
        let (first, second) = (Arc::new(1u32), Arc::new(2u32));
        assert!(registry.register(1, &first, || {}));
        assert!(!registry.register(2, &second, || {}));
        let mut seen = Vec::new();
        registry.for_each(|instance| {
            seen.push(**instance);
            registry.unregister(2, || {});
        });
        assert_eq!(seen, [1, 2]);
        assert!(!registry.is_empty());
        assert!(registry.unregister(1, || {}));
    }

    #[test]
    fn the_first_and_last_instance_run_their_work_before_another_can_register() {
        let registry = InstanceRegistry::new();
        let instance = Arc::new(1u32);
        let mut calls = Vec::new();
        registry.register(1, &instance, || {
            assert!(registry.instances.try_lock().is_none());
            calls.push("first");
        });
        registry.register(2, &instance, || calls.push("not the first"));
        registry.unregister(2, || calls.push("not the last"));
        registry.unregister(7, || calls.push("unknown"));
        registry.unregister(1, || {
            assert!(registry.instances.try_lock().is_none());
            calls.push("last");
        });
        registry.unregister(1, || calls.push("already gone"));
        assert_eq!(calls, ["first", "last"]);
    }

    /// Instances opening and closing on several threads: a clock started with the first instance
    /// and stopped with the last runs exactly while an instance is registered.
    #[test]
    fn a_clock_started_and_stopped_from_many_threads_matches_the_registry() {
        use std::sync::atomic::{AtomicBool, Ordering};

        static REGISTRY: InstanceRegistry<u32> = InstanceRegistry::new();
        static RUNNING: AtomicBool = AtomicBool::new(false);
        std::thread::scope(|scope| {
            for thread in 0..4u64 {
                scope.spawn(move || {
                    let instance = Arc::new(0u32);
                    for round in 0..2000 {
                        let token = thread * 10_000 + round;
                        REGISTRY.register(token, &instance, || {
                            assert!(!RUNNING.swap(true, Ordering::AcqRel));
                        });
                        assert!(RUNNING.load(Ordering::Acquire));
                        REGISTRY.unregister(token, || {
                            assert!(RUNNING.swap(false, Ordering::AcqRel));
                        });
                    }
                });
            }
        });
        assert!(REGISTRY.is_empty());
        assert!(!RUNNING.load(Ordering::Acquire));
    }

    #[test]
    fn an_instance_is_found_by_its_token_while_it_lives() {
        let registry = InstanceRegistry::new();
        let (first, second) = (Arc::new(1u32), Arc::new(2u32));
        registry.register(10, &first, || {});
        registry.register(20, &second, || {});
        assert_eq!(registry.get(20).as_deref(), Some(&2));
        assert_eq!(registry.get(30), None);
        drop(second);
        assert_eq!(
            registry.get(20),
            None,
            "an instance that was dropped is not live"
        );
        registry.unregister(10, || {});
        assert_eq!(registry.get(10), None);
    }
}
