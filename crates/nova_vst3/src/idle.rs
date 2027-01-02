//! The main thread's idle tick, and the process-wide list of live instances.
//!
//! VST3 gives a plugin no main-thread callback, so every instance's
//! [`Instance::idle`](crate::instance::Instance::idle) runs from the shared main-thread
//! tick (`nova_format_runtime::MainTick`: the main run loop on macOS, the UI thread's
//! message loop on Windows), started with the first instance and stopped with the last,
//! under the list's lock so a start can't race a stop. On Linux the host's
//! `IRunLoop`, which only an open editor's `IPlugFrame` offers, drives it; without an
//! editor the controller ticks on the host's own calls (`quirks::idle_rides_host_calls`).
//!
//! The Windows timer belongs to the thread that creates the first instance, which the SDK
//! says is the UI thread. A host that creates plugins on a thread with no message loop
//! gets no tick until it calls the controller.

use std::sync::Arc;

use nova_format_runtime::InstanceRegistry;

#[cfg(any(target_os = "macos", target_os = "windows"))]
use crate::guard;
use crate::instance::Instance;

/// The idle tick's period; plugin timers run no faster.
pub(crate) const TICK_MS: u32 = 30;

static INSTANCES: InstanceRegistry<Instance> = InstanceRegistry::new();

/// Adds a new instance and starts the timer with the first. `[main-thread]`
pub(crate) fn register(instance: &Arc<Instance>) {
    INSTANCES.register(instance.token, instance, timer::start);
}

/// Removes an instance (as it is dropped) and stops the timer with the last.
pub(crate) fn unregister(token: u64) {
    INSTANCES.unregister(token, timer::stop);
}

/// The live instance with `token`, for a controller adopting its processor's.
pub(crate) fn lookup(token: u64) -> Option<Arc<Instance>> {
    INSTANCES.get(token)
}

/// Runs every live instance's idle work. `[main-thread]`
#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(crate) fn tick() {
    INSTANCES.for_each(|instance| guard("vst3 idle tick", (), || instance.idle()));
}

/// Whether the host's run loop fires the plugin's timers itself.
pub(crate) fn has_host_timers(instance: &Instance) -> bool {
    #[cfg(target_os = "linux")]
    {
        instance.run_loop.lock().is_some()
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = instance;
        false
    }
}

mod timer {
    use nova_format_runtime::{MainTick, Tick};

    static TICK: MainTick = MainTick::new("vst3", super::TICK_MS);

    struct Idle;

    impl Tick for Idle {
        fn tick() {
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            super::tick();
        }
    }

    pub(super) fn start() {
        TICK.start::<Idle>();
    }

    pub(super) fn stop() {
        TICK.stop();
    }
}

#[cfg(target_os = "linux")]
pub(crate) use linux::{
    Attached, attach_run_loop, attach_run_loop_items, detach_run_loop, unregister_event_handler,
    unregister_timer_handler,
};

#[cfg(target_os = "linux")]
mod linux {
    use std::sync::Weak;

    use nova_plugin_api::PosixFdFlags;
    use vst3::Steinberg::Linux::{
        FileDescriptor, IEventHandler, IEventHandlerTrait, IRunLoop, IRunLoopTrait, ITimerHandler,
        ITimerHandlerTrait,
    };
    use vst3::Steinberg::kResultOk;
    use vst3::{Class, ComPtr, ComWrapper};

    use super::TICK_MS;
    use crate::guard;
    use crate::instance::Instance;

    /// The host's run loop an instance's editor frame offered, and the idle handler
    /// registered with it.
    pub(crate) struct Attached {
        run_loop: ComPtr<IRunLoop>,
        idle: ComPtr<ITimerHandler>,
    }

    struct IdleHandler(Weak<Instance>);

    impl Class for IdleHandler {
        type Interfaces = (ITimerHandler,);
    }

    impl ITimerHandlerTrait for IdleHandler {
        unsafe fn onTimer(&self) {
            guard("vst3 ITimerHandler::onTimer", (), || {
                if let Some(instance) = self.0.upgrade() {
                    instance.idle();
                }
            })
        }
    }

    struct TimerHandler(Weak<Instance>, u32);

    impl Class for TimerHandler {
        type Interfaces = (ITimerHandler,);
    }

    impl ITimerHandlerTrait for TimerHandler {
        unsafe fn onTimer(&self) {
            guard("vst3 ITimerHandler::onTimer", (), || {
                if let Some(instance) = self.0.upgrade() {
                    instance.fire_timer(self.1);
                }
            })
        }
    }

    struct FdHandler(Weak<Instance>, i32);

    impl Class for FdHandler {
        type Interfaces = (IEventHandler,);
    }

    impl IEventHandlerTrait for FdHandler {
        unsafe fn onFDIsSet(&self, _fd: FileDescriptor) {
            guard("vst3 IEventHandler::onFDIsSet", (), || {
                if let Some(instance) = self.0.upgrade() {
                    let flags = instance
                        .ui
                        .lock()
                        .fds
                        .iter()
                        .find(|entry| entry.fd == self.1)
                        .map_or(PosixFdFlags::READ, |entry| entry.flags);
                    instance.fire_fd(self.1, flags);
                }
            })
        }
    }

    fn run_loop_of(instance: &Instance) -> Option<ComPtr<IRunLoop>> {
        instance
            .run_loop
            .lock()
            .as_ref()
            .map(|attached| attached.run_loop.clone())
    }

    /// The editor's frame offers the host's run loop: tick, timers and fds go there.
    pub(crate) fn attach_run_loop(instance: &std::sync::Arc<Instance>, run_loop: ComPtr<IRunLoop>) {
        detach_run_loop(instance);
        let Some(idle) = ComWrapper::new(IdleHandler(std::sync::Arc::downgrade(instance)))
            .to_com_ptr::<ITimerHandler>()
        else {
            return;
        };
        // SAFETY: the host's run loop from the frame it just set, on the UI thread
        // (`setFrame`); the handler is a live object the run loop takes a reference to.
        let registered = unsafe { run_loop.registerTimer(idle.as_ptr(), u64::from(TICK_MS)) };
        if registered != kResultOk {
            // Not recorded as attached: the tick keeps riding the host's calls and the
            // plugin's timers keep firing from it.
            log::warn!("vst3: the host's run loop refused the idle timer ({registered})");
            return;
        }
        *instance.run_loop.lock() = Some(Attached { run_loop, idle });
        attach_run_loop_items(instance);
    }

    pub(crate) fn detach_run_loop(instance: &Instance) {
        let Some(attached) = instance.run_loop.lock().take() else {
            return;
        };
        // Taken out under the lock, unregistered with it released: the host may call back.
        let (timers, fds): (Vec<_>, Vec<_>) = {
            let mut ui = instance.ui.lock();
            (
                ui.timers
                    .iter_mut()
                    .filter_map(|timer| timer.handler.take())
                    .collect(),
                ui.fds
                    .iter_mut()
                    .filter_map(|fd| fd.handler.take())
                    .collect(),
            )
        };
        // SAFETY: the host's run loop, kept alive by `attached`, on the UI thread (the
        // view's `setFrame` or teardown); each handler was registered with it.
        unsafe {
            attached.run_loop.unregisterTimer(attached.idle.as_ptr());
            for handler in timers {
                attached.run_loop.unregisterTimer(handler.as_ptr());
            }
            for handler in fds {
                attached.run_loop.unregisterEventHandler(handler.as_ptr());
            }
        }
    }

    /// Registers timers and fds that aren't on the host's run loop yet.
    pub(crate) fn attach_run_loop_items(instance: &Instance) {
        let Some(run_loop) = run_loop_of(instance) else {
            return;
        };
        let Some(weak) =
            crate::idle::lookup(instance.token).map(|arc| std::sync::Arc::downgrade(&arc))
        else {
            return;
        };
        // What still needs a handler is copied out, registered with no lock held (the
        // host may call back), and each handler the host took is then recorded.
        let (timers, fds): (Vec<(u32, u32)>, Vec<i32>) = {
            let ui = instance.ui.lock();
            (
                ui.timers
                    .iter()
                    .filter(|timer| timer.handler.is_none())
                    .map(|timer| (timer.id(), timer.period()))
                    .collect(),
                ui.fds
                    .iter()
                    .filter(|fd| fd.handler.is_none())
                    .map(|fd| fd.fd)
                    .collect(),
            )
        };
        for (id, period) in timers {
            let Some(handler) =
                ComWrapper::new(TimerHandler(weak.clone(), id)).to_com_ptr::<ITimerHandler>()
            else {
                continue;
            };
            // SAFETY: the host's live run loop, on the UI thread (the plugin's
            // `[main-thread]` timer request, or `setFrame`); the handler is a live object.
            let registered = unsafe { run_loop.registerTimer(handler.as_ptr(), u64::from(period)) };
            if registered != kResultOk {
                log::warn!("vst3: the host's run loop refused timer {id} ({registered})");
                continue;
            }
            let mut ui = instance.ui.lock();
            if let Some(timer) = ui.timers.iter_mut().find(|timer| timer.id() == id) {
                timer.handler = Some(handler);
            }
        }
        for fd in fds {
            let Some(handler) =
                ComWrapper::new(FdHandler(weak.clone(), fd)).to_com_ptr::<IEventHandler>()
            else {
                continue;
            };
            // SAFETY: as for the timers.
            let registered = unsafe { run_loop.registerEventHandler(handler.as_ptr(), fd) };
            if registered != kResultOk {
                log::warn!("vst3: the host's run loop refused fd {fd} ({registered})");
                continue;
            }
            let mut ui = instance.ui.lock();
            if let Some(entry) = ui.fds.iter_mut().find(|entry| entry.fd == fd) {
                entry.handler = Some(handler);
            }
        }
    }

    pub(crate) fn unregister_timer_handler(instance: &Instance, handler: ComPtr<ITimerHandler>) {
        if let Some(run_loop) = run_loop_of(instance) {
            // SAFETY: the host's live run loop, on the UI thread (the plugin's
            // `[main-thread]` request); the handler was registered with it.
            unsafe { run_loop.unregisterTimer(handler.as_ptr()) };
        }
    }

    pub(crate) fn unregister_event_handler(instance: &Instance, handler: ComPtr<IEventHandler>) {
        if let Some(run_loop) = run_loop_of(instance) {
            // SAFETY: as for the timer handler.
            unsafe { run_loop.unregisterEventHandler(handler.as_ptr()) };
        }
    }
}
