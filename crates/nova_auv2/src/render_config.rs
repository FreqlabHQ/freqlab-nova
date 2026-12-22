//! What a render reads besides the processor, which the host sets from any thread: its
//! transport callbacks, where the plugin's MIDI goes, and the render notifies.
//!
//! The values live behind a spin lock. A render doesn't take it per block: it keeps a copy
//! under the processor lock and reads one counter to learn whether a setter has run since
//! ([`SharedRenderConfig::refresh`]).

use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::spin::SpinLock;
use crate::sys::*;

/// Render notifications a unit keeps; `AUBase` grows its list, these are reserved.
pub(crate) const MAX_RENDER_NOTIFIES: usize = 16;

/// A render notify and the context the host registered it with.
pub(crate) type Notify = (Option<RenderCallback>, *mut c_void);

#[derive(Clone, Copy)]
pub(crate) struct RenderConfig {
    pub(crate) host_callbacks: HostCallbackInfo,
    pub(crate) midi_callback: AUMIDIOutputCallbackStruct,
    /// The host's `AUMIDIEventListBlock`, retained.
    pub(crate) midi_block: *const c_void,
    notifies: [Notify; MAX_RENDER_NOTIFIES],
    notify_count: usize,
}

// SAFETY: the raw pointers are the host's callback contexts and its retained block: opaque
// handles the host gives the unit to pass back on its render thread, never dereferenced
// here, so moving the struct to the thread that takes the lock moves no thread-bound data.
unsafe impl Send for RenderConfig {}

impl RenderConfig {
    fn new() -> Self {
        Self {
            host_callbacks: HostCallbackInfo {
                hostUserData: std::ptr::null_mut(),
                beatAndTempoProc: None,
                musicalTimeLocationProc: None,
                transportStateProc: None,
                transportStateProc2: None,
            },
            midi_callback: AUMIDIOutputCallbackStruct {
                midiOutputCallback: None,
                userData: std::ptr::null_mut(),
            },
            midi_block: std::ptr::null(),
            notifies: [(None, std::ptr::null_mut()); MAX_RENDER_NOTIFIES],
            notify_count: 0,
        }
    }

    /// The render notifies, in the order the host added them.
    pub(crate) fn notifies(&self) -> &[Notify] {
        &self.notifies[..self.notify_count]
    }

    /// Adds a notify; false when the list is full.
    pub(crate) fn add_notify(&mut self, notify: Notify) -> bool {
        let Some(slot) = self.notifies.get_mut(self.notify_count) else {
            return false;
        };
        *slot = notify;
        self.notify_count += 1;
        true
    }

    /// Keeps the notifies `keep` answers true for, in order.
    pub(crate) fn retain_notifies(&mut self, keep: impl Fn(&Notify) -> bool) {
        let mut kept = 0;
        for index in 0..self.notify_count {
            if keep(&self.notifies[index]) {
                self.notifies[kept] = self.notifies[index];
                kept += 1;
            }
        }
        self.notify_count = kept;
    }
}

/// A render's copy of the configuration, kept under the processor lock.
pub(crate) struct CachedRenderConfig {
    /// [`SharedRenderConfig::generation`] when the copy was made; 0 for never.
    generation: u64,
    config: RenderConfig,
}

impl Default for CachedRenderConfig {
    fn default() -> Self {
        Self {
            generation: 0,
            config: RenderConfig::new(),
        }
    }
}

impl CachedRenderConfig {
    pub(crate) fn config(&self) -> &RenderConfig {
        &self.config
    }
}

/// The configuration as the host last set it.
pub(crate) struct SharedRenderConfig {
    config: SpinLock<RenderConfig>,
    /// Counts the changes, from 1. Written with the lock held, after the change;
    /// sequentially consistent on both sides, so a render that starts once a setter has
    /// returned sees the new count.
    generation: AtomicU64,
}

impl SharedRenderConfig {
    pub(crate) fn new() -> Self {
        Self {
            config: SpinLock::new(RenderConfig::new()),
            generation: AtomicU64::new(1),
        }
    }

    /// The configuration now. `[non-realtime]`
    pub(crate) fn get(&self) -> RenderConfig {
        *self.config.lock()
    }

    /// Changes the configuration; renders that start afterwards use the new one.
    /// `[non-realtime]`
    pub(crate) fn update<T>(&self, change: impl FnOnce(&mut RenderConfig) -> T) -> T {
        let mut config = self.config.lock();
        let result = change(&mut config);
        self.generation.fetch_add(1, Ordering::SeqCst);
        result
    }

    /// Brings a render's copy up to date when a setter has run since it was made: one
    /// load on the usual block. While a setter is inside, the copy stays as it is for
    /// this block (the render started before the setter returned) and is brought up to
    /// date by the next. `[realtime-safe]`
    pub(crate) fn refresh(&self, cached: &mut CachedRenderConfig) {
        if cached.generation == self.generation.load(Ordering::SeqCst) {
            return;
        }
        if let Some(config) = self.config.try_lock() {
            cached.config = *config;
            // No setter can count while the lock is held.
            cached.generation = self.generation.load(Ordering::SeqCst);
        }
    }

    /// The configuration now, for a render that can't reach its copy (another thread
    /// holds the processor); `None` while a setter is inside. `[realtime-safe]`
    pub(crate) fn try_get(&self) -> Option<RenderConfig> {
        self.config.try_lock().map(|config| *config)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn notify(context: usize) -> Notify {
        (None, context as *mut c_void)
    }

    #[test]
    fn a_copy_is_refreshed_only_after_a_change() {
        let shared = SharedRenderConfig::new();
        let mut cached = CachedRenderConfig::default();
        shared.refresh(&mut cached);
        assert!(cached.config().notifies().is_empty());

        assert!(shared.update(|config| config.add_notify(notify(7))));
        assert!(cached.config().notifies().is_empty(), "not before a render");
        shared.refresh(&mut cached);
        assert_eq!(cached.config().notifies().len(), 1);
        assert_eq!(cached.config().notifies()[0].1 as usize, 7);
    }

    #[test]
    fn a_render_keeps_its_copy_while_a_setter_is_inside() {
        let shared = SharedRenderConfig::new();
        let mut cached = CachedRenderConfig::default();
        shared.update(|config| config.add_notify(notify(1)));
        shared.refresh(&mut cached);
        shared.update(|config| {
            config.add_notify(notify(2));
        });
        {
            let _setter = shared.config.lock();
            shared.refresh(&mut cached);
            assert_eq!(cached.config().notifies().len(), 1, "it didn't wait");
            assert!(shared.try_get().is_none());
        }
        shared.refresh(&mut cached);
        assert_eq!(cached.config().notifies().len(), 2);
    }

    #[test]
    fn notifies_fill_up_and_are_removed_in_place() {
        let mut config = RenderConfig::new();
        for context in 0..MAX_RENDER_NOTIFIES {
            assert!(config.add_notify(notify(context)));
        }
        assert!(!config.add_notify(notify(99)), "full");
        config.retain_notifies(|notify| notify.1 as usize % 2 == 1);
        let kept: Vec<usize> = config
            .notifies()
            .iter()
            .map(|notify| notify.1 as usize)
            .collect();
        assert_eq!(kept, [1, 3, 5, 7, 9, 11, 13, 15]);
    }
}
