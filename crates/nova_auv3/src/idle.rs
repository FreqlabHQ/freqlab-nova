//! The work done on the main thread on each unit's behalf, and the process-wide list of
//! live units: a tick on the main run loop (the extension's, which `NSExtensionMain` runs)
//! announces what the plugin raised from any thread through key-value observing, hands the
//! plugin's edits to the parameter tree, runs the plugin's main-thread callback, restarts and
//! timers, and flushes parameters while the host isn't rendering.

use std::ffi::c_void;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use nova_au_common::engine::TICK_MS;
use nova_format_runtime::{InstanceRegistry, MainTimer};
use nova_plugin_api::ParamRescanFlags;
use objc2::msg_send;
use objc2::runtime::AnyObject;
use objc2_audio_toolbox::AUAudioUnit;
use objc2_foundation::NSString;

use crate::unit::Unit;

static UNITS: InstanceRegistry<Unit> = InstanceRegistry::new();
static TIMER: MainTimer = MainTimer::new("auv3");

/// Adds a new unit and starts the tick with the first.
pub(crate) fn register(unit: &Arc<Unit>) {
    UNITS.register(unit.engine.token, unit, || TIMER.start(TICK_MS, fire));
}

/// Removes a unit (as it closes) and stops the tick with the last.
pub(crate) fn unregister(token: u64) {
    UNITS.unregister(token, || TIMER.stop());
}

extern "C" fn fire(_timer: *mut c_void, _info: *mut c_void) {
    UNITS.for_each(|unit| nova_au_common::guard("auv3 idle", (), || unit.idle()));
}

/// Tells the unit's observers that `key` changed (key-value observing, as hosts watch
/// `latency`, `tailTime`, `allParameterValues`, `currentPreset` and `parameterTree`).
fn changed(object: &AnyObject, key: &str) {
    let key = NSString::from_str(key);
    // SAFETY: `object` is the unit's live `AUAudioUnit` and both messages are NSObject's
    // manual change notification, which takes an `NSString` key; sent as a pair on the
    // main thread, where the tick runs.
    unsafe {
        let _: () = msg_send![object, willChangeValueForKey: &*key];
        let _: () = msg_send![object, didChangeValueForKey: &*key];
    }
}

impl Unit {
    /// One main-thread tick. Skipped while a host call holds the unit on another thread:
    /// waiting could block the main thread while that call waits for it. `[main-thread]`
    fn idle(self: &Arc<Self>) {
        if self.engine.is_destroyed() {
            return;
        }
        let Some(_host) = self.host.try_lock() else {
            return;
        };
        // Declared after the lock's guard, so released before the lock is.
        let Some(object) = self.retained_object() else {
            return;
        };
        let object: &AnyObject = &object;
        if self.engine.tail_changed.swap(false, Ordering::AcqRel) {
            changed(object, "tailTime");
        }
        if self.requests.latency_changed.swap(false, Ordering::AcqRel) {
            changed(object, "latency");
        }
        let rescan = self.engine.requests.param_rescan.swap(0, Ordering::AcqRel);
        if rescan != 0 {
            self.rescan_params(object, ParamRescanFlags::from_bits_truncate(rescan));
        }
        if self.requests.preset_changed.swap(false, Ordering::AcqRel) {
            changed(object, "currentPreset");
        }
        if self
            .engine
            .requests
            .presets_changed
            .swap(false, Ordering::AcqRel)
        {
            changed(object, "userPresets");
        }
        // A state the plugin changed outside its parameters (other AUv3 plugins say so the
        // same way): hosts mark the document edited.
        let dirty = self
            .engine
            .requests
            .mark_dirty
            .swap(false, Ordering::AcqRel);
        if self.requests.values_changed.swap(false, Ordering::AcqRel) || dirty {
            changed(object, "allParameterValues");
        }
        self.engine.serve_callback();
        if let Some(size) = self.engine.requests.resize.take() {
            crate::view::resize_now(self, size);
        }
        if self.engine.requests.restart.swap(false, Ordering::AcqRel) {
            self.restart();
        }
        if self.engine.requests.process.swap(false, Ordering::AcqRel) {
            // The flush stands in while the host doesn't render.
            self.engine.requests.flush.store(true, Ordering::Release);
        }
        let tree = object.downcast_ref::<AUAudioUnit>().and_then(|unit| {
            // SAFETY: the unit's own live `AUAudioUnit`; `parameterTree` is a property
            // getter, read here off the render thread.
            unsafe { unit.parameterTree() }
        });
        if let Some(tree) = tree {
            self.deliver_edits(&tree);
        }
        // While nothing is allocated no render can come: the flush doesn't wait for one.
        self.engine
            .finish_tick(self.allocated.load(Ordering::Acquire), self.as_ref());
    }

    /// The plugin's parameter rescan: a new tree when the list or the parameters' info
    /// changed (hosts observe `parameterTree`), else new values (`allParameterValues`).
    fn rescan_params(self: &Arc<Self>, object: &AnyObject, flags: ParamRescanFlags) {
        if flags
            .intersects(ParamRescanFlags::LIST | ParamRescanFlags::INFO | ParamRescanFlags::TEXT)
        {
            let table = self
                .engine
                .replace_params(nova_au_common::params::ParamTable::build(
                    self.engine.caps.params.as_ref(),
                    &self.engine.clumps,
                ));
            let tree = crate::tree::build(self, &table);
            // SAFETY: the unit's own live `AUAudioUnit`, whose `setParameterTree:` takes
            // the tree just built and notifies its observers.
            unsafe {
                let _: () = msg_send![object, setParameterTree: &*tree];
            }
        } else {
            self.sync_values();
            changed(object, "allParameterValues");
            self.requests.values_changed.store(false, Ordering::Release);
        }
    }
}
