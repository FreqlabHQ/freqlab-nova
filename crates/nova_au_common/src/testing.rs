//! What the AU backends' own tests share: the fault-test plugin as an AU entry, time
//! stamps, and a host's buffer list. Behind the `testing` feature.

use std::sync::Arc;

use nova_format_runtime::testing::{FaultEntry, Faults};

use crate::buffers::BufferList;
use crate::entry::AuEntry;
use crate::sys::{AudioBufferList, AudioComponentDescription, AudioTimeStamp, AudioTimeStampFlags};

/// An AU entry over a new fault-test plugin, its switches, and the component description
/// a host would open it by.
pub fn fault_entry() -> (&'static AuEntry, Arc<Faults>, AudioComponentDescription) {
    let (entry, faults) = FaultEntry::leak();
    let description = AudioComponentDescription {
        componentType: u32::from_be_bytes(*b"aufx"),
        componentSubType: u32::from_be_bytes(*b"NFlt"),
        componentManufacturer: u32::from_be_bytes(*b"Frql"),
        componentFlags: 0,
        componentFlagsMask: 0,
    };
    (
        Box::leak(Box::new(AuEntry::new(entry))),
        faults,
        description,
    )
}

/// A time stamp at `sample_time`, with or without the flag that says it has one.
pub fn time_stamp(sample_time: f64, sample_time_valid: bool) -> AudioTimeStamp {
    AudioTimeStamp {
        mSampleTime: sample_time,
        mFlags: if sample_time_valid {
            AudioTimeStampFlags::SampleTimeValid
        } else {
            AudioTimeStampFlags::NothingValid
        },
        // SAFETY: the rest of the struct is integers and floats, for which zero is a value.
        ..unsafe { std::mem::zeroed() }
    }
}

/// A buffer list as a host passes one to a render: Float32 channels of `frames` samples.
pub struct HostList {
    list: BufferList,
    samples: Vec<Vec<f32>>,
    frames: usize,
}

impl std::fmt::Debug for HostList {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostList")
            .field("list", &self.list)
            .field("with_memory", &!self.samples.is_empty())
            .field("frames", &self.frames)
            .finish()
    }
}

impl HostList {
    /// A list whose every buffer has memory, filled with `fill` (so a test sees whether a
    /// render wrote it).
    pub fn with_memory(channels: u32, frames: usize, fill: f32) -> Self {
        let mut samples = vec![vec![fill; frames]; channels as usize];
        let mut list = BufferList::new(channels);
        let pointers: Vec<*mut f32> = samples.iter_mut().map(|c| c.as_mut_ptr()).collect();
        list.point(
            |channel| pointers[channel as usize].cast(),
            frames as u32 * 4,
        );
        Self {
            list,
            samples,
            frames,
        }
    }

    /// A list of null buffers: the unit points them at its own samples.
    pub fn without_memory(channels: u32, frames: usize) -> Self {
        let mut list = BufferList::new(channels);
        list.point(|_| std::ptr::null_mut(), 0);
        Self {
            list,
            samples: Vec::new(),
            frames,
        }
    }

    /// The list, to pass to a render.
    pub fn as_mut_ptr(&mut self) -> *mut AudioBufferList {
        self.list.as_mut_ptr()
    }

    /// The samples channel `channel`'s buffer points at now: the list's own memory, or
    /// whatever a render pointed it at.
    ///
    /// # Panics
    ///
    /// When the channel's buffer is null (or `channel` is out of range).
    pub fn channel(&mut self, channel: u32) -> Vec<f32> {
        let data = self.list.data(channel).cast::<f32>();
        assert!(!data.is_null(), "channel {channel} points at nothing");
        // SAFETY: the list's own memory of `frames` samples, or a buffer the unit under
        // test lent for a render of `frames`, read before the unit is used again.
        unsafe { std::slice::from_raw_parts(data, self.frames) }.to_vec()
    }

    /// Whether a render left the list's own memory as it was filled.
    pub fn own_memory_is(&self, value: f32) -> bool {
        self.samples.iter().flatten().all(|&sample| sample == value)
    }
}

/// A plugin that activates only on the main thread, as one that hosts other plugins does,
/// and records where it was activated and deactivated.
pub mod main_bound {
    use std::any::Any;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};

    use nova_plugin_api::{
        ActivateContext, ActivateResult, ActiveProcessor, InactiveProcessor, LogConfig,
        ParamFlushContext, ParamInfo, PluginDescriptor, PluginEntry, PluginError, PluginFactory,
        PluginInstance, PluginInstanceContext, PluginParamsQuery, PluginResult, ProcessContext,
        ProcessStatus,
    };

    use crate::entry::AuEntry;
    use crate::main_thread::is_main_thread;
    use crate::sys::AudioComponentDescription;

    /// What the plugin's instances have been asked, by thread.
    #[derive(Debug, Default)]
    pub struct Calls {
        /// Activations refused for being off the main thread.
        pub refused_off_main: AtomicU32,
        /// Activations on the main thread.
        pub activated_on_main: AtomicU32,
        /// Deactivations on the main thread.
        pub deactivated_on_main: AtomicU32,
        /// Deactivations elsewhere.
        pub deactivated_off_main: AtomicU32,
    }

    struct Entry {
        calls: Arc<Calls>,
        declares: bool,
    }

    /// An AU entry over the plugin, its record of calls, and the description a host would
    /// open it by. `declares` is what its instances answer
    /// `activation_needs_main_thread` with: false is a plugin that refuses elsewhere
    /// without having said so.
    pub fn entry(declares: bool) -> (&'static AuEntry, Arc<Calls>, AudioComponentDescription) {
        let calls = Arc::new(Calls::default());
        let entry: &'static Entry = Box::leak(Box::new(Entry {
            calls: calls.clone(),
            declares,
        }));
        let (_, _, description) = super::fault_entry();
        (Box::leak(Box::new(AuEntry::new(entry))), calls, description)
    }

    impl PluginEntry for Entry {
        fn log_config(&'static self) -> Option<&'static LogConfig> {
            None
        }

        fn plugin_factory(&self) -> Option<&dyn PluginFactory> {
            Some(self)
        }
    }

    impl PluginFactory for Entry {
        fn plugin_count(&self) -> u32 {
            1
        }

        fn plugin_descriptor(&self, index: u32) -> Option<PluginDescriptor> {
            // The fault-test plugin's identity serves: only the behaviour differs.
            (index == 0).then(nova_format_runtime::testing::descriptor)
        }

        fn create_plugin(
            &self,
            _plugin_id: &str,
            _context: PluginInstanceContext,
        ) -> Option<Box<dyn PluginInstance>> {
            Some(Box::new(Instance {
                calls: self.calls.clone(),
                declares: self.declares,
            }))
        }
    }

    struct Instance {
        calls: Arc<Calls>,
        declares: bool,
    }

    struct Processor;

    impl PluginInstance for Instance {
        fn activation_needs_main_thread(&self) -> bool {
            self.declares
        }

        fn initialize_processor(&mut self) -> PluginResult<Box<dyn InactiveProcessor>> {
            Ok(Box::new(Processor))
        }

        fn activate(
            &mut self,
            _context: ActivateContext,
            _processor: Box<dyn InactiveProcessor>,
        ) -> PluginResult<ActivateResult> {
            if !is_main_thread() {
                self.calls.refused_off_main.fetch_add(1, Ordering::Relaxed);
                return Err(PluginError::Message("activate off the main thread".into()));
            }
            self.calls.activated_on_main.fetch_add(1, Ordering::Relaxed);
            Ok(ActivateResult::new(Box::new(Processor)))
        }

        fn deactivate(
            &mut self,
            _processor: Box<dyn ActiveProcessor>,
        ) -> PluginResult<Box<dyn InactiveProcessor>> {
            let count = if is_main_thread() {
                &self.calls.deactivated_on_main
            } else {
                &self.calls.deactivated_off_main
            };
            count.fetch_add(1, Ordering::Relaxed);
            self.initialize_processor()
        }

        fn params(&self) -> Arc<dyn PluginParamsQuery> {
            Arc::new(NoParams)
        }
    }

    impl ActiveProcessor for Processor {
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

    impl InactiveProcessor for Processor {
        fn into_any(self: Box<Self>) -> Box<dyn Any + Send> {
            self
        }

        fn flush_params(&mut self, _context: ParamFlushContext<'_>) -> PluginResult<()> {
            Ok(())
        }
    }

    struct NoParams;

    impl PluginParamsQuery for NoParams {
        fn count(&self) -> u32 {
            0
        }

        fn get_info(&self, _index: u32) -> Option<ParamInfo> {
            None
        }

        fn get_value(&self, _param_id: u32) -> PluginResult<f64> {
            Err(PluginError::InvalidParameter)
        }

        fn value_to_text(&self, _param_id: u32, _value: f64) -> PluginResult<String> {
            Err(PluginError::InvalidParameter)
        }

        fn text_to_value(&self, _param_id: u32, _text: &str) -> PluginResult<f64> {
            Err(PluginError::InvalidParameter)
        }
    }
}
