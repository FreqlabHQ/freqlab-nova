//! The work done off the render thread on the instance's behalf, and the process-wide list
//! of live instances.
//!
//! Two clocks drive it. A `CFRunLoopTimer` on the main run loop runs each instance's
//! main-thread work: property notifications, the plugin's main-thread callback, restarts,
//! resizes, parameter flushes while the host isn't rendering, and the plugin's timers. A
//! background thread hands the plugin's parameter edits to the host's parameter listeners
//! (`AUEventListenerNotify` is thread-safe but allocates, so never from the render thread);
//! it needs no main run loop, which a host polling its listeners from a worker doesn't
//! spin.

use std::ffi::c_void;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use nova_au_common::engine::{Edit, TICK_MS};
use nova_format_runtime::{InstanceRegistry, MainTimer};
use nova_plugin_api::{AudioPortsRescanFlags, ParamRescanFlags};

use crate::instance::Instance;
use crate::sys::*;

static INSTANCES: InstanceRegistry<Instance> = InstanceRegistry::new();
static NOTIFIER_RUNNING: AtomicBool = AtomicBool::new(false);
static TIMER: MainTimer = MainTimer::new("au");

/// Adds a new instance and starts the clocks with the first.
pub(crate) fn register(instance: &Arc<Instance>) {
    INSTANCES.register(instance.engine.token, instance, || {
        TIMER.start(TICK_MS, fire)
    });
    if !NOTIFIER_RUNNING.swap(true, Ordering::AcqRel) {
        let started = std::thread::Builder::new()
            .name("nova-au-parameters".into())
            .spawn(notifier);
        if let Err(error) = started {
            NOTIFIER_RUNNING.store(false, Ordering::Release);
            log::warn!(
                "au: no parameter notifier thread ({error}); plugin edits won't reach the host"
            );
        }
    }
}

/// Removes an instance (as it closes) and stops the main-thread timer with the last.
pub(crate) fn unregister(token: u64) {
    INSTANCES.unregister(token, || TIMER.stop());
}

/// The parameter notifier: every tick, each instance's edits to its host's listeners. It
/// ends once no instance is left. It polls because the edits come from the render thread,
/// which can't wake a sleeping thread without a system call.
fn notifier() {
    // Kept between ticks, so a tick allocates nothing.
    let mut live = Vec::new();
    loop {
        std::thread::sleep(Duration::from_millis(u64::from(TICK_MS)));
        if INSTANCES.when_empty(|| NOTIFIER_RUNNING.store(false, Ordering::Release)) {
            return;
        }
        INSTANCES.live_into(&mut live);
        for instance in live.drain(..) {
            crate::guard("au parameter notifier", (), || instance.deliver_edits());
        }
    }
}

/// Runs every live instance's main-thread work. `[main-thread]`
extern "C" fn fire(_timer: *mut c_void, _info: *mut c_void) {
    INSTANCES.for_each(|instance| crate::guard("au idle", (), || instance.idle()));
}

/// The main-thread tick's state an instance keeps.
#[derive(Default)]
pub(crate) struct TickState {
    mark_dirty_held_since: Option<Instant>,
}

impl Instance {
    /// The plugin's parameter edits to the host's listeners, in order. Only the notifier
    /// thread calls it (the edit queue has one consumer).
    fn deliver_edits(&self) {
        while let Some(edit) = self.engine.edits.pop() {
            match edit {
                Edit::Begin(id) => self.notify_param(EVENT_BEGIN_GESTURE, id),
                Edit::Value(id) => self.notify_param(EVENT_PARAMETER_VALUE_CHANGE, id),
                Edit::End(id) => self.notify_param(EVENT_END_GESTURE, id),
            }
        }
    }

    /// One main-thread tick. Skipped while a host call holds the instance on another
    /// thread: waiting could block the main thread while that call waits for it.
    /// `[main-thread]`
    fn idle(self: &Arc<Self>) {
        if self.engine.is_destroyed() {
            return;
        }
        let Some(_host) = self.host.try_lock() else {
            return;
        };
        if self.engine.tail_changed.swap(false, Ordering::AcqRel) {
            self.property_changed(kAudioUnitProperty_TailTime, kAudioUnitScope_Global, 0);
        }
        if self.requests.bypass_changed.swap(false, Ordering::AcqRel) {
            self.property_changed(kAudioUnitProperty_BypassEffect, kAudioUnitScope_Global, 0);
        }
        if self
            .requests
            .midi_mappings_changed
            .swap(false, Ordering::AcqRel)
        {
            self.property_changed(
                kAudioUnitProperty_AllParameterMIDIMappings,
                kAudioUnitScope_Global,
                0,
            );
        }
        let rescan = self.engine.requests.param_rescan.swap(0, Ordering::AcqRel);
        if rescan != 0 {
            self.announce_param_rescan(ParamRescanFlags::from_bits_truncate(rescan));
        }
        if self
            .engine
            .requests
            .presets_changed
            .swap(false, Ordering::AcqRel)
        {
            self.list_user_presets();
        }
        let ports = self.requests.port_rescan.swap(0, Ordering::AcqRel);
        if ports != 0 {
            self.plugin_rescanned_ports(AudioPortsRescanFlags::from_bits_truncate(ports));
        }
        self.mark_dirty_when_gestures_end();
        self.engine.serve_callback();
        if let Some(size) = self.engine.requests.resize.take() {
            crate::view::resize_now(self, size);
        }
        if self.engine.requests.restart.swap(false, Ordering::AcqRel) {
            self.restart();
        }
        if self.engine.requests.process.swap(false, Ordering::AcqRel) {
            // AU can't make the host render; what's owned here is the plugin's own
            // activation, which a restart may have left down.
            let down = !self.engine.lock_proc().rendering;
            if self.initialized.load(Ordering::Acquire) && down {
                self.activate_logged();
            }
            self.engine.requests.flush.store(true, Ordering::Release);
        }
        self.engine.finish_tick(true, self.as_ref());
    }

    /// Hosts don't hear of a `mark_dirty` while a gesture the plugin opened is still open
    /// (for at most a few seconds): then `ClassInfo` changes, and `PresentPreset` too,
    /// because Logic listens to that and not to `ClassInfo`.
    pub(crate) fn mark_dirty_when_gestures_end(&self) {
        if !self.engine.requests.mark_dirty.load(Ordering::Acquire) {
            return;
        }
        let mut tick = self.tick.lock();
        let open = self.engine.open_gestures.load(Ordering::Acquire);
        let held_for = if open > 0 {
            tick.mark_dirty_held_since
                .get_or_insert_with(Instant::now)
                .elapsed()
        } else {
            Duration::ZERO
        };
        if crate::quirks::dirty_state_waits(open, held_for) {
            return;
        }
        tick.mark_dirty_held_since = None;
        drop(tick);
        if self
            .engine
            .requests
            .mark_dirty
            .swap(false, Ordering::AcqRel)
        {
            for property in crate::quirks::DIRTY_STATE_PROPERTIES {
                self.property_changed(property, kAudioUnitScope_Global, 0);
            }
        }
    }
}
