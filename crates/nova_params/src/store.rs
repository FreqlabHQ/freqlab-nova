//! Lock-free parameter values shared by the audio thread, the editor and the host.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::spec::ParamSpec;

/// Plain values for one plugin instance. Reads and writes are single atomic operations,
/// so the audio thread never waits.
pub struct ParamStore {
    specs: &'static [ParamSpec],
    values: Box<[AtomicU64]>,
    // Set on every change; the editor drains these to push only what changed.
    dirty: Box<[AtomicBool]>,
    /// Counts stores that changed a value, so the audio thread can tell a block with no
    /// change from any thread without loading every value.
    changes: AtomicU64,
    // (id, index), sorted by id, for O(log n) lookup by host ID.
    by_id: Box<[(u32, usize)]>,
}

impl std::fmt::Debug for ParamStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Each parameter's key and plain value, as `snapshot` gives them.
        f.debug_map()
            .entries(
                self.specs
                    .iter()
                    .enumerate()
                    .map(|(index, spec)| (spec.key, self.get_at(index))),
            )
            .finish()
    }
}

impl ParamStore {
    /// A store with every parameter at its default and marked changed.
    pub fn new(specs: &'static [ParamSpec]) -> Self {
        let mut by_id: Vec<(u32, usize)> =
            specs.iter().enumerate().map(|(i, s)| (s.id, i)).collect();
        by_id.sort_unstable();
        Self {
            specs,
            values: specs
                .iter()
                .map(|spec| AtomicU64::new(spec.default.to_bits()))
                .collect(),
            dirty: specs.iter().map(|_| AtomicBool::new(true)).collect(),
            changes: AtomicU64::new(0),
            by_id: by_id.into_boxed_slice(),
        }
    }

    /// The parameters, in index order.
    pub fn specs(&self) -> &'static [ParamSpec] {
        self.specs
    }

    /// The index of the parameter with host ID `id`.
    pub fn index_of(&self, id: u32) -> Option<usize> {
        self.by_id
            .binary_search_by_key(&id, |(param, _)| *param)
            .ok()
            .map(|position| self.by_id[position].1)
    }

    /// The parameter with host ID `id`.
    pub fn spec(&self, id: u32) -> Option<&'static ParamSpec> {
        self.index_of(id).map(|index| &self.specs[index])
    }

    /// The parameter with plugin.toml key `key` (a linear search: not for the audio
    /// thread).
    pub fn spec_by_key(&self, key: &str) -> Option<&'static ParamSpec> {
        self.specs.iter().find(|spec| spec.key == key)
    }

    /// `[any-thread]` Plain value by index.
    ///
    /// # Panics
    ///
    /// If `index` isn't a parameter's.
    #[inline]
    pub fn get_at(&self, index: usize) -> f64 {
        f64::from_bits(self.values[index].load(Ordering::Acquire))
    }

    /// `[any-thread]` Plain value by host ID.
    pub fn get(&self, id: u32) -> Option<f64> {
        self.index_of(id).map(|index| self.get_at(index))
    }

    /// `[any-thread]` Stores a plain value (clamped) and returns what was stored.
    ///
    /// # Panics
    ///
    /// If `index` isn't a parameter's.
    #[inline]
    pub fn set_at(&self, index: usize, plain: f64) -> f64 {
        let value = self.specs[index].clamp(plain);
        let previous = self.values[index].swap(value.to_bits(), Ordering::AcqRel);
        if previous != value.to_bits() {
            self.dirty[index].store(true, Ordering::Release);
            // After the value: a reader that sees the new count sees the new value.
            self.changes.fetch_add(1, Ordering::Release);
        }
        value
    }

    /// `[any-thread]` How many stores have changed a value so far. Unchanged since a
    /// read of every value means no value changed since then (a store racing with that
    /// read shows up as a new count by the next look).
    #[inline]
    pub fn changes(&self) -> u64 {
        self.changes.load(Ordering::Acquire)
    }

    /// `[any-thread]` Stores a plain value (clamped) by host ID and returns what was
    /// stored; `None` for an unknown ID.
    pub fn set(&self, id: u32, plain: f64) -> Option<f64> {
        self.index_of(id).map(|index| self.set_at(index, plain))
    }

    /// `[ui-thread]` Calls `f(index, value)` for each value changed since the last drain.
    pub fn drain_dirty(&self, mut f: impl FnMut(usize, f64)) {
        for (index, dirty) in self.dirty.iter().enumerate() {
            if dirty.swap(false, Ordering::AcqRel) {
                f(index, self.get_at(index));
            }
        }
    }

    /// Forgets a pending change notification for one parameter (the editor already has
    /// the value: it set it and got the result back).
    pub fn clear_dirty(&self, index: usize) {
        if let Some(dirty) = self.dirty.get(index) {
            dirty.store(false, Ordering::Release);
        }
    }

    /// Sets every parameter to its default.
    pub fn reset_to_defaults(&self) {
        for (index, spec) in self.specs.iter().enumerate() {
            self.set_at(index, spec.default);
        }
    }

    /// Every parameter's key and plain value, in index order. Allocates. Values are read
    /// one at a time, so a load running at the same moment can be seen half applied.
    pub fn snapshot(&self) -> Vec<(&'static str, f64)> {
        self.specs
            .iter()
            .enumerate()
            .map(|(index, spec)| (spec.key, self.get_at(index)))
            .collect()
    }

    /// The index of the bypass parameter, if the plugin declares one.
    pub fn bypass_index(&self) -> Option<usize> {
        self.specs.iter().position(|spec| spec.bypass)
    }
}
