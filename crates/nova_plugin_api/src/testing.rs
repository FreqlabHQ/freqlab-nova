//! [`NativeTestHost`]: drives a plugin through the core's traits with no format in
//! between.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use crate::{
    ActivateContext, ActiveProcessor, AudioPortBuffer, AudioPortsRescanFlags, AudioProcessBuffer,
    DetectedHost, EntryContext, EventBuffer, EventLists, GuiSize, HostAudioPorts, HostContext,
    HostFamily, HostGui, HostLifecycle, HostNotePorts, HostParams, HostRunLoop, HostState,
    InactiveProcessor, InputEvent, InputEventQueue, InputEvents, LoadedFormat,
    NotePortsRescanFlags, OutputEvent, OutputEvents, ParamClearFlags, ParamFlushContext,
    ParamRescanFlags, PluginEntry, PluginError, PluginInstance, PluginInstanceContext,
    PluginResult, ProcessContext, ProcessStatus, SystemContext, TransportEvent,
};

/// Room for input events per block.
const INPUT_EVENT_CAPACITY: usize = 4096;
/// Room for output events per block, and for their SysEx bytes.
const OUTPUT_EVENT_CAPACITY: usize = 4096;
const OUTPUT_SYSEX_BYTES: usize = 64 * 1024;

/// What the plugin asked of the host, counted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NativeHostCalls {
    /// Restart requests (`HostLifecycle::request_restart`).
    pub restart: u32,
    /// Requests to start processing again.
    pub process: u32,
    /// Main-thread callback requests.
    pub callback: u32,
    /// Parameter flush requests.
    pub flush: u32,
    /// Parameter rescans.
    pub param_rescans: u32,
    /// Times the state was marked dirty.
    pub mark_dirty: u32,
}

#[derive(Default)]
struct TestHost {
    restart: AtomicU32,
    process: AtomicU32,
    callback: AtomicU32,
    callback_pending: AtomicBool,
    flush: AtomicU32,
    param_rescans: AtomicU32,
    mark_dirty: AtomicU32,
}

impl HostParams for TestHost {
    fn request_flush(&self) {
        self.flush.fetch_add(1, Ordering::Relaxed);
    }

    fn rescan(&self, _flags: ParamRescanFlags) {
        self.param_rescans.fetch_add(1, Ordering::Relaxed);
    }

    fn clear(&self, _param_id: u32, _flags: ParamClearFlags) {}
}

impl HostState for TestHost {
    fn mark_dirty(&self) {
        self.mark_dirty.fetch_add(1, Ordering::Relaxed);
    }
}

impl HostAudioPorts for TestHost {
    fn is_rescan_flag_supported(&self, _flag: AudioPortsRescanFlags) -> bool {
        true
    }
}

impl HostNotePorts for TestHost {
    fn rescan(&self, _flags: NotePortsRescanFlags) {}
}

impl HostLifecycle for TestHost {
    fn request_restart(&self) {
        self.restart.fetch_add(1, Ordering::Relaxed);
    }

    fn request_process(&self) {
        self.process.fetch_add(1, Ordering::Relaxed);
    }

    fn request_callback(&self) {
        self.callback.fetch_add(1, Ordering::Relaxed);
        self.callback_pending.store(true, Ordering::Release);
    }
}

impl HostGui for TestHost {
    fn request_resize(&self, _size: GuiSize) -> PluginResult<()> {
        Err(PluginError::Message("the test host has no window".into()))
    }
}

impl HostRunLoop for TestHost {}

/// One block's output: every output port, `ports[port][channel][frame]`.
#[derive(Debug, Clone, PartialEq)]
pub struct NativeOutput {
    /// The samples the plugin wrote, `frames` per channel.
    pub ports: Vec<Vec<Vec<f32>>>,
    /// What `process` returned.
    pub status: ProcessStatus,
}

/// A plugin instance driven directly through [`PluginInstance`] and its processors, as a
/// native backend does. For tests that must not depend on a backend, and for checking a
/// backend against the core.
///
/// Audio is 32-bit, one buffer per channel of each port the plugin declares, allocated at
/// activation.
pub struct NativeTestHost {
    entry: &'static dyn PluginEntry,
    instance: Option<Box<dyn PluginInstance>>,
    inactive: Option<Box<dyn InactiveProcessor>>,
    active: Option<Box<dyn ActiveProcessor>>,
    host: Arc<TestHost>,
    input_channels: Vec<u32>,
    output_channels: Vec<u32>,
    inputs: Vec<Vec<Vec<f32>>>,
    outputs: Vec<Vec<Vec<f32>>>,
    input_events: InputEventQueue,
    output_events: EventBuffer,
}

impl std::fmt::Debug for NativeTestHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NativeTestHost")
            .field("input_channels", &self.input_channels)
            .field("output_channels", &self.output_channels)
            .field("active", &self.active.is_some())
            .finish_non_exhaustive()
    }
}

/// What the plugin is created with: `host` behind every proxy, and a host context that
/// names the same `format` as the instance context does.
fn instance_context(host: &Arc<TestHost>, format: LoadedFormat) -> PluginInstanceContext {
    let (host_context, _) = HostContext::new(
        DetectedHost {
            family: HostFamily::Unknown,
            display_name: "Nova native test host".to_string(),
            process_name: "nova-native-test-host".to_string(),
            process_path: String::new(),
            version: None,
        },
        format,
        SystemContext::detect(),
    );
    PluginInstanceContext {
        host_params: host.clone(),
        host_state: host.clone(),
        host_audio_ports: host.clone(),
        host_note_ports: host.clone(),
        host_lifecycle: host.clone(),
        host_gui: host.clone(),
        host_run_loop: host.clone(),
        host_context,
        format,
        processor_fault: Arc::default(),
    }
}

impl NativeTestHost {
    /// Initializes `entry` and creates the plugin with ID `plugin_id`, loaded as `format`.
    ///
    /// # Errors
    ///
    /// The entry's `init` error, [`PluginError::Message`] when the factory has no plugin
    /// `plugin_id`, or the instance's `initialize_processor` error.
    pub fn new(
        entry: &'static dyn PluginEntry,
        plugin_id: &str,
        format: LoadedFormat,
    ) -> PluginResult<Self> {
        entry.init(EntryContext { plugin_path: None })?;
        let host = Arc::new(TestHost::default());
        let context = instance_context(&host, format);
        let mut instance = entry
            .plugin_factory()
            .and_then(|factory| factory.create_plugin(plugin_id, context))
            .ok_or_else(|| PluginError::Message(format!("no plugin {plugin_id}").into()))?;
        let inactive = instance.initialize_processor()?;
        instance.host_extensions_ready();
        Ok(Self {
            entry,
            instance: Some(instance),
            inactive: Some(inactive),
            active: None,
            host,
            input_channels: Vec::new(),
            output_channels: Vec::new(),
            inputs: Vec::new(),
            outputs: Vec::new(),
            input_events: InputEventQueue::with_capacity(INPUT_EVENT_CAPACITY),
            output_events: EventBuffer::with_capacity(OUTPUT_EVENT_CAPACITY, OUTPUT_SYSEX_BYTES),
        })
    }

    /// The plugin instance, for calling its capabilities directly.
    ///
    /// # Panics
    ///
    /// If the instance is gone, which only happens while this host is being dropped.
    #[expect(
        clippy::expect_used,
        reason = "the instance is only taken out in `drop`, after which nothing can call this"
    )]
    pub fn instance(&self) -> &dyn PluginInstance {
        self.instance
            .as_deref()
            .expect("the instance lives until drop")
    }

    /// What the plugin has asked of the host so far.
    pub fn calls(&self) -> NativeHostCalls {
        let count = |counter: &AtomicU32| counter.load(Ordering::Relaxed);
        NativeHostCalls {
            restart: count(&self.host.restart),
            process: count(&self.host.process),
            callback: count(&self.host.callback),
            flush: count(&self.host.flush),
            param_rescans: count(&self.host.param_rescans),
            mark_dirty: count(&self.host.mark_dirty),
        }
    }

    /// Runs the main-thread callback the plugin asked for, if it asked. True when it ran.
    pub fn run_main_thread(&mut self) -> bool {
        if !self.host.callback_pending.swap(false, Ordering::AcqRel) {
            return false;
        }
        if let Some(instance) = self.instance.as_mut() {
            instance.on_main_thread();
        }
        true
    }

    /// Activates at `sample_rate` for blocks of up to `max_frames`, sizing the buffers for
    /// the ports the plugin declares.
    ///
    /// # Errors
    ///
    /// [`PluginError::InvalidState`] when already active, otherwise the plugin's own
    /// `activate` error; the host then asks the plugin for a fresh inactive processor, as
    /// a backend does.
    pub fn activate(
        &mut self,
        sample_rate: f64,
        min_frames: u32,
        max_frames: u32,
    ) -> PluginResult<()> {
        let inactive = self.inactive.take().ok_or(PluginError::InvalidState)?;
        let instance = self.instance.as_mut().ok_or(PluginError::InvalidState)?;
        let channels = |is_input| -> Vec<u32> {
            instance.audio_ports().map_or_else(Vec::new, |ports| {
                (0..ports.audio_port_count(is_input))
                    .filter_map(|index| ports.audio_port_info(index, is_input))
                    .map(|info| info.channel_count)
                    .collect()
            })
        };
        self.input_channels = channels(true);
        self.output_channels = channels(false);
        let buffers = |channels: &[u32]| -> Vec<Vec<Vec<f32>>> {
            channels
                .iter()
                .map(|&count| vec![vec![0.0; max_frames as usize]; count as usize])
                .collect()
        };
        self.inputs = buffers(&self.input_channels);
        self.outputs = buffers(&self.output_channels);
        let result = instance.activate(
            ActivateContext {
                sample_rate,
                min_frames_count: min_frames,
                max_frames_count: max_frames,
                process_mode: None,
                sample_format: None,
                host_tail: None,
            },
            inactive,
        );
        match result {
            Ok(result) => {
                self.active = Some(result.processor);
                Ok(())
            }
            Err(error) => {
                // A failed activate consumed the inactive processor: start again.
                self.inactive = Some(instance.initialize_processor()?);
                Err(error)
            }
        }
    }

    /// Deactivates the plugin.
    ///
    /// # Errors
    ///
    /// [`PluginError::InvalidState`] when not active, otherwise the plugin's own
    /// `deactivate` error.
    pub fn deactivate(&mut self) -> PluginResult<()> {
        let active = self.active.take().ok_or(PluginError::InvalidState)?;
        let instance = self.instance.as_mut().ok_or(PluginError::InvalidState)?;
        self.inactive = Some(instance.deactivate(active)?);
        Ok(())
    }

    /// One block of `frames` samples. `inputs[port][channel]` is copied into the input
    /// buffers (shorter or missing channels read silence); `events` must be sorted by time.
    /// The block's output events are in [`NativeTestHost::output_events`] until the next
    /// call.
    ///
    /// # Errors
    ///
    /// [`PluginError::InvalidState`] when not active, [`PluginError::InvalidParameter`]
    /// when `frames` is more than the activation's `max_frames`,
    /// [`PluginError::Message`] for more events than the queue holds (4096), otherwise
    /// the processor's own error.
    pub fn process(
        &mut self,
        frames: u32,
        inputs: &[Vec<Vec<f32>>],
        events: &[InputEvent<'_>],
        transport: Option<TransportEvent>,
    ) -> PluginResult<NativeOutput> {
        let active = self.active.as_mut().ok_or(PluginError::InvalidState)?;
        let frames_usize = frames as usize;
        for (port, buffers) in self.inputs.iter_mut().enumerate() {
            for (channel, buffer) in buffers.iter_mut().enumerate() {
                let source = inputs
                    .get(port)
                    .and_then(|port| port.get(channel))
                    .map_or(&[][..], Vec::as_slice);
                let buffer = buffer
                    .get_mut(..frames_usize)
                    .ok_or(PluginError::InvalidParameter)?;
                let copied = source.len().min(frames_usize);
                buffer[..copied].copy_from_slice(&source[..copied]);
                buffer[copied..].fill(0.0);
            }
        }
        for buffers in &mut self.outputs {
            for buffer in buffers {
                buffer.fill(0.0);
            }
        }
        let mut input_pointers: Vec<Vec<*mut f32>> = self
            .inputs
            .iter_mut()
            .map(|port| {
                port.iter_mut()
                    .map(|channel| channel.as_mut_ptr())
                    .collect()
            })
            .collect();
        let mut output_pointers: Vec<Vec<*mut f32>> = self
            .outputs
            .iter_mut()
            .map(|port| {
                port.iter_mut()
                    .map(|channel| channel.as_mut_ptr())
                    .collect()
            })
            .collect();
        let port = |pointers: &mut Vec<*mut f32>| AudioPortBuffer {
            data32: pointers.as_mut_ptr(),
            data64: std::ptr::null_mut(),
            channel_count: pointers.len() as u32,
            latency: 0,
            constant_mask: 0,
        };
        let input_ports: Vec<AudioPortBuffer> = input_pointers.iter_mut().map(port).collect();
        let mut output_ports: Vec<AudioPortBuffer> = output_pointers.iter_mut().map(port).collect();
        // SAFETY: every channel pointer points at a buffer of at least `frames` samples
        // owned by `self`, alive for the call, and no two buffers overlap.
        let audio = unsafe {
            AudioProcessBuffer::from_raw_buffers(&input_ports, &mut output_ports, frames)
        }?;

        let mut block = self.input_events.begin();
        for event in events {
            block.push(event.clone());
        }
        if block.dropped() > 0 {
            return Err(PluginError::Message("too many input events".into()));
        }
        self.output_events.clear();
        let status = active.process(ProcessContext::new(
            frames,
            audio,
            EventLists {
                input: InputEvents::from_slice(block.events()),
                output: OutputEvents::from_buffer(&mut self.output_events),
            },
            transport,
        ))?;
        Ok(NativeOutput {
            ports: self
                .outputs
                .iter()
                .map(|port| {
                    port.iter()
                        .map(|channel| channel[..frames_usize].to_vec())
                        .collect()
                })
                .collect(),
            status,
        })
    }

    /// Parameter changes outside `process`, to whichever processor the plugin has.
    ///
    /// # Errors
    ///
    /// [`PluginError::InvalidState`] when the plugin has no processor (after a failed
    /// deactivation), otherwise the processor's own error.
    pub fn flush_params(&mut self, events: &[InputEvent<'_>]) -> PluginResult<()> {
        let mut block = self.input_events.begin();
        for event in events {
            block.push(event.clone());
        }
        self.output_events.clear();
        let context = ParamFlushContext::new(EventLists {
            input: InputEvents::from_slice(block.events()),
            output: OutputEvents::from_buffer(&mut self.output_events),
        });
        match (self.active.as_mut(), self.inactive.as_mut()) {
            (Some(active), _) => active.flush_params(context),
            (None, Some(inactive)) => inactive.flush_params(context),
            (None, None) => Err(PluginError::InvalidState),
        }
    }

    /// The output events of the last `process` or `flush_params` call.
    pub fn output_events(&self) -> impl Iterator<Item = OutputEvent<'_>> + '_ {
        self.output_events.iter()
    }
}

impl Drop for NativeTestHost {
    fn drop(&mut self) {
        let Some(mut instance) = self.instance.take() else {
            return;
        };
        if let Some(active) = self.active.take()
            && let Ok(inactive) = instance.deactivate(active)
        {
            drop(inactive);
        }
        drop(self.inactive.take());
        instance.destroy();
        drop(instance);
        self.entry.deinit();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_host_context_names_the_format_the_instance_is_loaded_as() {
        let host = Arc::new(TestHost::default());
        for format in [
            LoadedFormat::Clap,
            LoadedFormat::Vst3,
            LoadedFormat::Auv2,
            LoadedFormat::Auv3,
            LoadedFormat::Aax,
            LoadedFormat::Standalone,
        ] {
            let context = instance_context(&host, format);
            assert_eq!(context.format, format);
            assert_eq!(context.host_context.plugin_format, format);
        }
    }
}
