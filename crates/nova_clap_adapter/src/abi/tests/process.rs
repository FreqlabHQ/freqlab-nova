//! Blocks: what the host finds in its buffers, and is answered, when the processor is
//! missing, busy, failing or has panicked.

use super::*;

#[test]
fn processing_follows_the_processor_not_start_and_stop() {
    let (entry, faults) = FaultEntry::leak();
    let registration: &'static EntryRegistration =
        Box::leak(Box::new(EntryRegistration::new(entry)));
    let instance = create_initialized(registration, ptr::null());
    let plugin = handle(&instance);

    // SAFETY: the instance's own plugin.
    assert!(!unsafe { plugin_start_processing(plugin) });
    assert!(activate(&instance));
    // A wrapper that never calls `start_processing`, or stops and carries on: the block
    // is processed all the same.
    let mut block = Block::new(8);
    assert_eq!(block.process(plugin), CLAP_PROCESS_CONTINUE);
    // SAFETY: the instance's own plugin.
    unsafe { plugin_stop_processing(plugin) };
    assert_eq!(block.process(plugin), CLAP_PROCESS_CONTINUE);
    assert_eq!(faults.process_calls(), 2);
    // SAFETY: the instance's own plugin.
    assert!(unsafe { plugin_start_processing(plugin) });

    // SAFETY: the instance's own plugin.
    unsafe { plugin_deactivate(plugin) };
    assert_eq!(block.process(plugin), CLAP_PROCESS_SLEEP);
    assert_eq!(
        block.outputs(),
        [0.0; 16],
        "an inactive plugin plays silence"
    );
}

/// One stereo-in, stereo-out block of host memory, pre-filled with a value no test
/// expects so that an untouched output shows.
struct Block {
    frames: u32,
    inputs: [Vec<f32>; 2],
    outputs: [Vec<f32>; 2],
}

impl Block {
    const STALE: f32 = 9.0;

    fn new(frames: usize) -> Self {
        Self {
            frames: frames as u32,
            inputs: [vec![0.25; frames], vec![0.25; frames]],
            outputs: [vec![Self::STALE; frames], vec![Self::STALE; frames]],
        }
    }

    fn process(&mut self, plugin: *const clap_plugin) -> clap_process_status {
        for channel in &mut self.outputs {
            channel.fill(Self::STALE);
        }
        let mut input_channels = self.inputs.each_mut().map(|channel| channel.as_mut_ptr());
        let mut output_channels = self.outputs.each_mut().map(|channel| channel.as_mut_ptr());
        let port = |channels: &mut [*mut f32; 2]| clap_audio_buffer {
            data32: channels.as_mut_ptr(),
            data64: ptr::null_mut(),
            channel_count: 2,
            latency: 0,
            constant_mask: 0,
        };
        let input = port(&mut input_channels);
        let mut output = port(&mut output_channels);
        let process = clap_process {
            steady_time: -1,
            frames_count: self.frames,
            transport: ptr::null(),
            audio_inputs: &raw const input,
            audio_outputs: &raw mut output,
            audio_inputs_count: 1,
            audio_outputs_count: 1,
            in_events: ptr::null(),
            out_events: ptr::null(),
        };
        // SAFETY: a live plugin (caller) and a complete block whose buffers are this
        // struct's, each `frames` samples.
        unsafe { plugin_process(plugin, &raw const process) }
    }

    /// Both output channels, one after the other.
    fn outputs(&self) -> Vec<f32> {
        self.outputs.concat()
    }
}

#[test]
fn a_processor_that_panics_is_silenced_and_not_called_again_until_reactivation() {
    let (entry, faults) = FaultEntry::leak();
    let registration: &'static EntryRegistration =
        Box::leak(Box::new(EntryRegistration::new(entry)));
    let instance = create_initialized(registration, ptr::null());
    let plugin = handle(&instance);
    assert!(activate(&instance));
    let mut block = Block::new(8);

    assert_eq!(block.process(plugin), CLAP_PROCESS_CONTINUE);
    assert_eq!(block.outputs(), [MARK; 16]);

    // The processor writes part of the block, then panics: the host gets an error for
    // this block and silence in all of it.
    faults.panic_in_process.store(true, Ordering::Relaxed);
    assert_eq!(block.process(plugin), CLAP_PROCESS_ERROR);
    assert_eq!(block.outputs(), [0.0; 16]);
    let calls_at_the_panic = faults.process_calls();

    // The fault is cured, but the processor's state is not to be trusted: it stays
    // silent, asleep and uncalled.
    faults.panic_in_process.store(false, Ordering::Relaxed);
    for _ in 0..3 {
        assert_eq!(block.process(plugin), CLAP_PROCESS_SLEEP);
        assert_eq!(block.outputs(), [0.0; 16]);
    }
    assert_eq!(faults.process_calls(), calls_at_the_panic);

    // A new activation builds a new processor and clears the latch.
    // SAFETY: the instance's own plugin.
    unsafe { plugin_deactivate(plugin) };
    assert!(activate(&instance));
    assert_eq!(block.process(plugin), CLAP_PROCESS_CONTINUE);
    assert_eq!(block.outputs(), [MARK; 16]);
}

#[test]
fn a_block_the_processor_fails_is_silent_and_the_next_is_processed() {
    let (entry, faults) = FaultEntry::leak();
    let registration: &'static EntryRegistration =
        Box::leak(Box::new(EntryRegistration::new(entry)));
    let instance = create_initialized(registration, ptr::null());
    let plugin = handle(&instance);
    assert!(activate(&instance));
    let mut block = Block::new(8);

    faults.fail_process.store(true, Ordering::Relaxed);
    for _ in 0..2 {
        assert_eq!(block.process(plugin), CLAP_PROCESS_ERROR);
        assert_eq!(block.outputs(), [0.0; 16]);
    }
    assert_eq!(faults.process_calls(), 2, "an error doesn't latch");
    assert!(instance.processor_fault.is_failing());

    faults.fail_process.store(false, Ordering::Relaxed);
    assert_eq!(block.process(plugin), CLAP_PROCESS_CONTINUE);
    assert_eq!(block.outputs(), [MARK; 16]);
    assert!(!instance.processor_fault.is_failing());
}

#[test]
fn a_block_that_finds_the_processor_busy_is_silent_and_the_host_keeps_calling() {
    let (entry, faults) = FaultEntry::leak();
    let registration: &'static EntryRegistration =
        Box::leak(Box::new(EntryRegistration::new(entry)));
    let instance = create_initialized(registration, ptr::null());
    let plugin = handle(&instance);
    assert!(activate(&instance));
    let mut block = Block::new(8);

    // Another thread's flush holds the processor for the length of this block.
    let status = instance
        .with_processor_mut(|_| block.process(plugin))
        .unwrap();
    // SLEEP would let the host stop calling until the next event.
    assert_eq!(status, CLAP_PROCESS_CONTINUE);
    assert_eq!(block.outputs(), [0.0; 16]);
    assert_eq!(faults.process_calls(), 0);

    assert_eq!(block.process(plugin), CLAP_PROCESS_CONTINUE);
    assert_eq!(block.outputs(), [MARK; 16]);
}

#[test]
fn a_panic_in_reset_silences_the_processor_too() {
    let (entry, faults) = FaultEntry::leak();
    let registration: &'static EntryRegistration =
        Box::leak(Box::new(EntryRegistration::new(entry)));
    let instance = create_initialized(registration, ptr::null());
    let plugin = handle(&instance);
    assert!(activate(&instance));
    let mut block = Block::new(8);

    faults.panic_in_reset.store(true, Ordering::Relaxed);
    // SAFETY: the instance's own plugin.
    unsafe { plugin_reset(plugin) };
    assert_eq!(faults.reset_calls(), 1);

    assert_eq!(block.process(plugin), CLAP_PROCESS_SLEEP);
    assert_eq!(block.outputs(), [0.0; 16]);
    assert_eq!(
        faults.process_calls(),
        0,
        "a half-reset processor is not run"
    );
    // Nor reset again.
    // SAFETY: the instance's own plugin.
    unsafe { plugin_reset(plugin) };
    assert_eq!(faults.reset_calls(), 1);
}

/// `params.flush` with no events, as a host calls it between blocks.
fn flush(instance: &Hosted) {
    let params = extension::<clap_plugin_params>(instance, CLAP_EXT_PARAMS).expect("params");
    // SAFETY: the instance's own plugin; null event lists read as empty.
    unsafe { (params.flush.unwrap())(handle(instance), ptr::null(), ptr::null()) };
}

#[test]
fn a_panic_in_flush_silences_the_processor_too() {
    let (entry, faults) = FaultEntry::leak();
    let registration: &'static EntryRegistration =
        Box::leak(Box::new(EntryRegistration::new(entry)));
    let instance = create_initialized(registration, ptr::null());
    let plugin = handle(&instance);
    assert!(activate(&instance));
    let mut block = Block::new(8);

    faults.panic_in_flush.store(true, Ordering::Relaxed);
    flush(&instance);
    assert_eq!(faults.flush_calls(), 1);

    // A processor that unwound out of a flush is no more to be trusted than one that
    // unwound out of a block.
    faults.panic_in_flush.store(false, Ordering::Relaxed);
    assert_eq!(block.process(plugin), CLAP_PROCESS_SLEEP);
    assert_eq!(block.outputs(), [0.0; 16]);
    assert_eq!(faults.process_calls(), 0);
    flush(&instance);
    assert_eq!(faults.flush_calls(), 1, "nor flushed again");

    // SAFETY: the instance's own plugin.
    unsafe { plugin_deactivate(plugin) };
    assert!(activate(&instance));
    flush(&instance);
    assert_eq!(faults.flush_calls(), 2);
    assert_eq!(block.process(plugin), CLAP_PROCESS_CONTINUE);
}

#[test]
fn a_processor_that_panicked_is_not_flushed() {
    let (entry, faults) = FaultEntry::leak();
    let registration: &'static EntryRegistration =
        Box::leak(Box::new(EntryRegistration::new(entry)));
    let instance = create_initialized(registration, ptr::null());
    let plugin = handle(&instance);
    assert!(activate(&instance));
    let mut block = Block::new(8);

    flush(&instance);
    assert_eq!(faults.flush_calls(), 1);
    faults.panic_in_process.store(true, Ordering::Relaxed);
    assert_eq!(block.process(plugin), CLAP_PROCESS_ERROR);

    flush(&instance);
    assert_eq!(faults.flush_calls(), 1);
    // The inactive processor is what deactivation made of the faulted one: no flush
    // reaches it either, until an activation has built a new processor.
    // SAFETY: the instance's own plugin.
    unsafe { plugin_deactivate(plugin) };
    assert!(instance.processor_fault.is_tripped());
    flush(&instance);
    assert!(activate(&instance));
    assert!(!instance.processor_fault.is_tripped());
}

#[test]
fn a_stop_the_busy_processor_could_not_take_is_made_by_the_next_block_or_deactivation() {
    let (registration, log) = plugin(Behaviour::default());
    let instance = create_initialized(registration, ptr::null());
    let plugin = handle(&instance);
    let stops = || log.stop_processing.load(Ordering::Relaxed);
    let stop_while_busy = || {
        // A flush or block running on another thread.
        instance.processor_busy.store(true, Ordering::Release);
        // SAFETY: the instance's own plugin.
        unsafe { plugin_stop_processing(plugin) };
        instance.processor_busy.store(false, Ordering::Release);
    };
    assert!(activate(&instance));
    stop_while_busy();
    assert_eq!(stops(), 0);
    let mut block = Block::new(8);
    assert_eq!(block.process(plugin), CLAP_PROCESS_CONTINUE);
    assert_eq!(stops(), 1, "the next block made it first");
    assert_eq!(block.process(plugin), CLAP_PROCESS_CONTINUE);
    assert_eq!(stops(), 1, "and only once");

    stop_while_busy();
    // SAFETY: the instance's own plugin.
    unsafe { plugin_deactivate(plugin) };
    assert_eq!(stops(), 2, "the deactivation made it");
    assert!(activate(&instance));
    assert_eq!(block.process(plugin), CLAP_PROCESS_CONTINUE);
    assert_eq!(stops(), 2, "nothing was left for the next activation");
}

#[test]
fn a_panic_in_stop_processing_silences_the_processor_too() {
    let (registration, log) = plugin(Behaviour {
        panics_in_stop_processing: true,
        ..Behaviour::default()
    });
    let instance = create_initialized(registration, ptr::null());
    let plugin = handle(&instance);
    assert!(activate(&instance));
    let mut block = Block::new(8);
    assert_eq!(block.process(plugin), CLAP_PROCESS_CONTINUE);

    // SAFETY: the instance's own plugin.
    unsafe { plugin_stop_processing(plugin) };
    assert_eq!(log.stop_processing.load(Ordering::Relaxed), 1);
    assert_eq!(block.process(plugin), CLAP_PROCESS_SLEEP);
    assert_eq!(block.outputs(), [0.0; 16]);
    // Nor stopped again.
    // SAFETY: the instance's own plugin.
    unsafe { plugin_stop_processing(plugin) };
    assert_eq!(log.stop_processing.load(Ordering::Relaxed), 1);
}

/// The editor's side of a panic: the instance's fault record says so with the panic's
/// text, the plugin's restart request reaches the host as `request_restart`, and the
/// host's restart (a deactivation and an activation) clears it and processes again.
#[test]
fn a_panic_reaches_the_plugins_fault_record_and_the_hosts_restart_clears_it() {
    let recorder = RecordingHost::default();
    let host = recorder.clap_host();
    let (entry, faults) = FaultEntry::leak();
    let registration: &'static EntryRegistration =
        Box::leak(Box::new(EntryRegistration::new(entry)));
    let instance = create_initialized(registration, &host);
    let plugin = handle(&instance);
    assert!(activate(&instance));
    let fault = faults.fault();
    assert!(!fault.is_tripped());

    let mut block = Block::new(8);
    faults.panic_in_process.store(true, Ordering::Relaxed);
    assert_eq!(block.process(plugin), CLAP_PROCESS_ERROR);
    assert!(fault.is_tripped());
    assert_eq!(
        fault.message().as_deref(),
        Some("fault test: process panicked on request")
    );

    faults.panic_in_process.store(false, Ordering::Relaxed);
    faults.request_restart();
    assert_eq!(RecordingHost::count(&recorder.request_restart), 1);
    // The host restarts the plugin.
    // SAFETY: the instance's own plugin.
    unsafe { plugin_deactivate(plugin) };
    assert!(fault.is_tripped(), "until a new processor is built");
    assert!(activate(&instance));
    assert!(!fault.is_tripped());
    assert_eq!(fault.message(), None);
    assert_eq!(block.process(plugin), CLAP_PROCESS_CONTINUE);
    assert_eq!(block.outputs(), [MARK; 16]);
}
