//! CLAP timer-support and posix-fd-support through the adapter, with a recording host.

use std::sync::Arc;

use clap_sys::ext::posix_fd_support::{
    CLAP_EXT_POSIX_FD_SUPPORT, CLAP_POSIX_FD_ERROR, CLAP_POSIX_FD_READ,
    clap_plugin_posix_fd_support,
};
use clap_sys::ext::timer_support::{CLAP_EXT_TIMER_SUPPORT, clap_plugin_timer_support};
use parking_lot::Mutex;

use super::test_support::{
    NoParams, RecordingHost, TestProcessor, create_initialized, destroy, extension,
};
use crate::entry::EntryRegistration;
use nova_plugin_api::{
    ActivateContext, ActivateResult, ActiveProcessor, HostRunLoop, InactiveProcessor, LogConfig,
    PluginDescriptor, PluginEntry, PluginFactory, PluginInstance, PluginInstanceContext,
    PluginLatencyExtension, PluginParamsQuery, PluginPosixFdSupportExtension, PluginResult,
    PluginTimerSupportExtension, PosixFdFlags,
};

const TEST_FD: i32 = 42;

/// What the test plugin does with the host's run loop.
#[derive(Clone, Copy, PartialEq)]
enum Mode {
    /// Offers neither extension.
    Absent,
    /// Registers a timer and an fd from `host_extensions_ready` and leaves them registered.
    Register,
    /// As `Register`, and unregisters them itself from `destroy`.
    RegisterAndUnregister,
    /// Tries to register while it is being constructed.
    RegisterDuringConstruction,
}

/// The callback log, one line per call.
type Callbacks = Arc<Mutex<Vec<String>>>;

/// A registration for the run-loop plugin in `mode`, kept for the life of the test
/// process as registrations are, and the log of its instances.
fn plugin(mode: Mode) -> (&'static EntryRegistration, Callbacks) {
    let callbacks = Callbacks::default();
    let entry: &'static RunLoopEntry = Box::leak(Box::new(RunLoopEntry {
        mode,
        callbacks: callbacks.clone(),
    }));
    (
        Box::leak(Box::new(EntryRegistration::new(entry))),
        callbacks,
    )
}

#[test]
fn the_extensions_are_offered_only_when_the_product_has_them() {
    let recorder = RecordingHost::default();
    let host = recorder.clap_host();

    let absent = create_initialized(plugin(Mode::Absent).0, &host);
    assert!(extension::<clap_plugin_timer_support>(&absent, CLAP_EXT_TIMER_SUPPORT).is_none());
    assert!(
        extension::<clap_plugin_posix_fd_support>(&absent, CLAP_EXT_POSIX_FD_SUPPORT).is_none()
    );

    let present = create_initialized(plugin(Mode::Register).0, &host);
    assert!(extension::<clap_plugin_timer_support>(&present, CLAP_EXT_TIMER_SUPPORT).is_some());
    assert!(
        extension::<clap_plugin_posix_fd_support>(&present, CLAP_EXT_POSIX_FD_SUPPORT).is_some()
    );
}

#[test]
fn host_callbacks_reach_the_product_with_their_timer_id_and_fd_flags() {
    let recorder = RecordingHost::default();
    let host = recorder.clap_host();
    let (registration, callbacks) = plugin(Mode::Register);
    let instance = create_initialized(registration, &host);

    // Registered from `host_extensions_ready`, once the proxies are live.
    let (timer_id, period) = recorder.timers.lock()[0];
    assert_eq!(period, 10);
    assert_eq!(
        *recorder.fds.lock(),
        [(TEST_FD, CLAP_POSIX_FD_READ | CLAP_POSIX_FD_ERROR)]
    );

    let timer_support =
        extension::<clap_plugin_timer_support>(&instance, CLAP_EXT_TIMER_SUPPORT).unwrap();
    let posix_fd_support =
        extension::<clap_plugin_posix_fd_support>(&instance, CLAP_EXT_POSIX_FD_SUPPORT).unwrap();
    // SAFETY: the instance's own plugin, for both calls.
    unsafe {
        (timer_support.on_timer.unwrap())(&raw const instance.plugin, timer_id);
        (posix_fd_support.on_fd.unwrap())(&raw const instance.plugin, TEST_FD, CLAP_POSIX_FD_READ);
    }
    assert_eq!(
        *callbacks.lock(),
        [format!("timer {timer_id}"), format!("fd {TEST_FD} read")]
    );
}

#[test]
fn destroy_unregisters_what_the_product_left_registered() {
    let recorder = RecordingHost::default();
    let host = recorder.clap_host();
    let instance = create_initialized(plugin(Mode::Register).0, &host);
    assert_eq!(recorder.timers.lock().len(), 1);
    assert_eq!(recorder.fds.lock().len(), 1);

    destroy(instance);
    assert!(recorder.timers.lock().is_empty());
    assert!(recorder.fds.lock().is_empty());
}

#[test]
fn the_product_can_unregister_from_destroy() {
    let recorder = RecordingHost::default();
    let host = recorder.clap_host();
    let (registration, callbacks) = plugin(Mode::RegisterAndUnregister);
    let instance = create_initialized(registration, &host);

    destroy(instance);
    assert!(recorder.timers.lock().is_empty());
    assert!(recorder.fds.lock().is_empty());
    assert_eq!(
        *callbacks.lock(),
        ["unregistered timer true", "unregistered fd true"]
    );
}

#[test]
fn registering_while_being_constructed_does_nothing() {
    let recorder = RecordingHost::default();
    let host = recorder.clap_host();
    let (registration, callbacks) = plugin(Mode::RegisterDuringConstruction);
    let _instance = create_initialized(registration, &host);

    assert!(recorder.timers.lock().is_empty());
    assert!(recorder.fds.lock().is_empty());
    assert_eq!(
        *callbacks.lock(),
        ["construction: timer support false, timer None, fd support false, fd false"]
    );
}

const DESCRIPTOR: PluginDescriptor = PluginDescriptor {
    id: "dev.nova.run-loop-test",
    name: "Run Loop Test",
    vendor: "Nova",
    url: "https://example.invalid",
    manual_url: "",
    support_url: "",
    version: "0.0.0",
    description: "",
    features: &[],
    auv2: None,
    vst3: None,
    lv2: None,
    aax: None,
};

struct RunLoopEntry {
    mode: Mode,
    callbacks: Callbacks,
}

impl PluginEntry for RunLoopEntry {
    fn log_config(&'static self) -> Option<&'static LogConfig> {
        None
    }

    fn plugin_factory(&self) -> Option<&dyn PluginFactory> {
        Some(self)
    }
}

impl PluginFactory for RunLoopEntry {
    fn plugin_count(&self) -> u32 {
        1
    }

    fn plugin_descriptor(&self, index: u32) -> Option<PluginDescriptor> {
        (index == 0).then_some(DESCRIPTOR)
    }

    fn create_plugin(
        &self,
        _plugin_id: &str,
        context: PluginInstanceContext,
    ) -> Option<Box<dyn PluginInstance>> {
        let callbacks = self.callbacks.clone();
        if self.mode == Mode::RegisterDuringConstruction {
            let run_loop = &context.host_run_loop;
            callbacks.lock().push(format!(
                "construction: timer support {}, timer {:?}, fd support {}, fd {}",
                run_loop.has_timer_support(),
                run_loop.register_timer(10),
                run_loop.has_posix_fd_support(),
                run_loop.register_fd(TEST_FD, PosixFdFlags::READ),
            ));
        }
        Some(Box::new(RunLoopPlugin {
            mode: self.mode,
            host_run_loop: context.host_run_loop,
            timer_id: None,
            extension: Arc::new(RecordingExtension(callbacks.clone())),
            callbacks,
        }))
    }
}

struct RunLoopPlugin {
    mode: Mode,
    host_run_loop: Arc<dyn HostRunLoop>,
    timer_id: Option<u32>,
    extension: Arc<RecordingExtension>,
    callbacks: Callbacks,
}

struct RecordingExtension(Callbacks);

impl PluginTimerSupportExtension for RecordingExtension {
    fn on_timer(&self, timer_id: u32) {
        self.0.lock().push(format!("timer {timer_id}"));
    }
}

impl PluginPosixFdSupportExtension for RecordingExtension {
    fn on_fd(&self, fd: i32, flags: PosixFdFlags) {
        let read = if flags.contains(PosixFdFlags::READ) {
            " read"
        } else {
            ""
        };
        self.0.lock().push(format!("fd {fd}{read}"));
    }
}

impl PluginInstance for RunLoopPlugin {
    fn initialize_processor(&mut self) -> PluginResult<Box<dyn InactiveProcessor>> {
        Ok(Box::new(TestProcessor))
    }

    fn activate(
        &mut self,
        _context: ActivateContext,
        _processor: Box<dyn InactiveProcessor>,
    ) -> PluginResult<ActivateResult> {
        Ok(ActivateResult::new(Box::new(TestProcessor)))
    }

    fn deactivate(
        &mut self,
        _processor: Box<dyn ActiveProcessor>,
    ) -> PluginResult<Box<dyn InactiveProcessor>> {
        Ok(Box::new(TestProcessor))
    }

    fn host_extensions_ready(&mut self) {
        if matches!(self.mode, Mode::Register | Mode::RegisterAndUnregister) {
            assert!(self.host_run_loop.has_timer_support());
            assert!(self.host_run_loop.has_posix_fd_support());
            self.timer_id = self.host_run_loop.register_timer(10);
            assert!(
                self.host_run_loop
                    .register_fd(TEST_FD, PosixFdFlags::READ.union(PosixFdFlags::ERROR))
            );
        }
    }

    fn destroy(&mut self) {
        if self.mode == Mode::RegisterAndUnregister {
            let timer = self
                .timer_id
                .is_some_and(|id| self.host_run_loop.unregister_timer(id));
            let fd = self.host_run_loop.unregister_fd(TEST_FD);
            let mut callbacks = self.callbacks.lock();
            callbacks.push(format!("unregistered timer {timer}"));
            callbacks.push(format!("unregistered fd {fd}"));
        }
    }

    fn params(&self) -> Arc<dyn PluginParamsQuery> {
        Arc::new(NoParams)
    }

    fn latency(&self) -> Option<Arc<dyn PluginLatencyExtension>> {
        Some(Arc::new(NoLatency))
    }

    fn timer_support(&self) -> Option<Arc<dyn PluginTimerSupportExtension>> {
        (self.mode != Mode::Absent)
            .then(|| self.extension.clone() as Arc<dyn PluginTimerSupportExtension>)
    }

    fn posix_fd_support(&self) -> Option<Arc<dyn PluginPosixFdSupportExtension>> {
        (self.mode != Mode::Absent)
            .then(|| self.extension.clone() as Arc<dyn PluginPosixFdSupportExtension>)
    }
}

struct NoLatency;

impl PluginLatencyExtension for NoLatency {
    fn latency_frames(&self) -> u32 {
        0
    }
}
