//! The main-thread emulation, against a plugin that records where and how often its
//! `[main-thread]` calls arrive: `host_extensions_ready` runs on the main thread (the
//! backend's own on Linux), a callback the plugin asks for from another thread reaches
//! `on_main_thread`, and a timer it registers fires.

use std::any::Any;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nova_plugin_api::{
    ActivateContext, ActivateResult, ActiveProcessor, HostLifecycle, HostRunLoop,
    InactiveProcessor, LogConfig, ParamFlushContext, ParamInfo, PluginDescriptor, PluginEntry,
    PluginFactory, PluginInstance, PluginInstanceContext, PluginParamsQuery, PluginResult,
    PluginTimerSupportExtension, ProcessContext, ProcessStatus,
};

use super::{Host, descriptor};
use crate::Lv2Entry;

/// Calls `done` until it answers true, ticking the main thread where the backend doesn't
/// run one of its own (the test process has no main run loop or message loop).
pub(super) fn wait_for_main_thread(done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !done() {
        assert!(
            Instant::now() < deadline,
            "the main thread didn't get to it"
        );
        if !cfg!(target_os = "linux") {
            crate::main_thread::tick();
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[derive(Default)]
struct Record {
    ready_on: Mutex<Option<String>>,
    callbacks: AtomicU32,
    timer_ticks: AtomicU32,
    lifecycle: Mutex<Option<Arc<dyn HostLifecycle>>>,
    run_loop: Mutex<Option<Arc<dyn HostRunLoop>>>,
}

struct Probe(Arc<Record>);

impl PluginEntry for Probe {
    fn log_config(&'static self) -> Option<&'static LogConfig> {
        None
    }

    fn plugin_factory(&self) -> Option<&dyn PluginFactory> {
        Some(self)
    }
}

impl PluginFactory for Probe {
    fn plugin_count(&self) -> u32 {
        1
    }

    fn plugin_descriptor(&self, index: u32) -> Option<PluginDescriptor> {
        (index == 0).then(|| PluginDescriptor {
            id: "com.freqlab.nova.main-thread-probe",
            ..nova_format_runtime::testing::descriptor()
        })
    }

    fn create_plugin(
        &self,
        _plugin_id: &str,
        context: PluginInstanceContext,
    ) -> Option<Box<dyn PluginInstance>> {
        *self.0.lifecycle.lock().unwrap() = Some(context.host_lifecycle.clone());
        *self.0.run_loop.lock().unwrap() = Some(context.host_run_loop.clone());
        Some(Box::new(ProbeInstance(self.0.clone())))
    }
}

struct ProbeInstance(Arc<Record>);
struct Silent;
struct NoParams;
struct Timers(Arc<Record>);

impl PluginInstance for ProbeInstance {
    fn initialize_processor(&mut self) -> PluginResult<Box<dyn InactiveProcessor>> {
        Ok(Box::new(Silent))
    }

    fn activate(
        &mut self,
        _context: ActivateContext,
        _processor: Box<dyn InactiveProcessor>,
    ) -> PluginResult<ActivateResult> {
        Ok(ActivateResult::new(Box::new(Silent)))
    }

    fn deactivate(
        &mut self,
        _processor: Box<dyn ActiveProcessor>,
    ) -> PluginResult<Box<dyn InactiveProcessor>> {
        Ok(Box::new(Silent))
    }

    fn host_extensions_ready(&mut self) {
        let thread = std::thread::current().name().unwrap_or("").to_owned();
        *self.0.ready_on.lock().unwrap() = Some(thread);
        if let Some(run_loop) = self.0.run_loop.lock().unwrap().as_ref() {
            assert!(run_loop.has_timer_support());
            assert!(run_loop.register_timer(5).is_some());
        }
    }

    fn on_main_thread(&mut self) {
        self.0.callbacks.fetch_add(1, Ordering::Relaxed);
    }

    fn params(&self) -> Arc<dyn PluginParamsQuery> {
        Arc::new(NoParams)
    }

    fn timer_support(&self) -> Option<Arc<dyn PluginTimerSupportExtension>> {
        Some(Arc::new(Timers(self.0.clone())))
    }
}

impl PluginTimerSupportExtension for Timers {
    fn on_timer(&self, _timer_id: u32) {
        self.0.timer_ticks.fetch_add(1, Ordering::Relaxed);
    }
}

impl ActiveProcessor for Silent {
    fn into_any(self: Box<Self>) -> Box<dyn Any + Send> {
        self
    }

    fn process(&mut self, _context: ProcessContext<'_>) -> PluginResult<ProcessStatus> {
        Ok(ProcessStatus::Continue)
    }

    fn flush_params(&mut self, _context: ParamFlushContext<'_>) -> PluginResult<()> {
        Ok(())
    }
}

impl InactiveProcessor for Silent {
    fn into_any(self: Box<Self>) -> Box<dyn Any + Send> {
        self
    }

    fn flush_params(&mut self, _context: ParamFlushContext<'_>) -> PluginResult<()> {
        Ok(())
    }
}

impl PluginParamsQuery for NoParams {
    fn count(&self) -> u32 {
        0
    }

    fn get_info(&self, _index: u32) -> Option<ParamInfo> {
        None
    }

    fn get_value(&self, _param_id: u32) -> PluginResult<f64> {
        Err(nova_plugin_api::PluginError::InvalidParameter)
    }

    fn value_to_text(&self, _param_id: u32, _value: f64) -> PluginResult<String> {
        Err(nova_plugin_api::PluginError::InvalidParameter)
    }

    fn text_to_value(&self, _param_id: u32, _text: &str) -> PluginResult<f64> {
        Err(nova_plugin_api::PluginError::InvalidParameter)
    }
}

#[test]
fn main_thread_calls_callbacks_and_timers_arrive_on_the_main_thread() {
    let record = Arc::new(Record::default());
    let entry: &'static Probe = Box::leak(Box::new(Probe(record.clone())));
    let lv2: &'static Lv2Entry = Box::leak(Box::new(Lv2Entry::new(entry)));
    let host = Host::instantiate(descriptor(lv2));
    let ready_on = record.ready_on.lock().unwrap().clone();
    if cfg!(target_os = "linux") {
        assert_eq!(ready_on.as_deref(), Some("nova-lv2-main"));
    } else {
        assert!(ready_on.is_some(), "on the instantiating thread");
    }
    // Asked for from another thread (a worker, the audio thread).
    let lifecycle = record.lifecycle.lock().unwrap().clone().unwrap();
    std::thread::spawn(move || lifecycle.request_callback())
        .join()
        .unwrap();
    wait_for_main_thread(|| record.callbacks.load(Ordering::Relaxed) == 1);
    wait_for_main_thread(|| record.timer_ticks.load(Ordering::Relaxed) >= 2);
    drop(host);
}
