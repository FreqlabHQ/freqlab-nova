//! The instance driven through the calls a host makes, over the fault-test plugin.

use std::ffi::c_void;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use nova_au_common::testing::{HostList, fault_entry, time_stamp};
use nova_format_runtime::testing::{Faults, MARK};

use nova_au_common::engine::MAX_FRAMES_LIMIT;

use crate::instance::Instance;
use crate::sys::*;

const FRAMES: u32 = 64;

fn open() -> (Arc<Instance>, Arc<Faults>) {
    let (entry, faults, description) = fault_entry();
    // The unit handle is only ever passed back to listeners, and these tests add none
    // that read it.
    let instance = Instance::create(entry, 0, description, std::ptr::null_mut())
        .expect("the fault-test plugin");
    (instance, faults)
}

fn set<T>(instance: &Arc<Instance>, id: u32, scope: u32, value: &T) -> OSStatus {
    // SAFETY: `value` is a live value of the size given; each test passes the type the
    // property takes.
    unsafe {
        instance.set_property(
            id,
            scope,
            0,
            (value as *const T).cast(),
            size_of::<T>() as u32,
        )
    }
}

/// Removes a property's value: null data, size 0.
fn remove(instance: &Arc<Instance>, id: u32, scope: u32) -> OSStatus {
    // SAFETY: null data is the removal form, which reads nothing.
    unsafe { instance.set_property(id, scope, 0, std::ptr::null(), 0) }
}

fn render(instance: &Instance, sample_time: f64, list: &mut HostList) -> (OSStatus, u32) {
    let mut flags = 0;
    // SAFETY: the test's own list, alive for the call.
    let status = unsafe {
        instance.render(
            &mut flags,
            &time_stamp(sample_time, true),
            0,
            FRAMES,
            list.as_mut_ptr(),
        )
    };
    (status, flags)
}

fn all(samples: &[f32], value: f32) -> bool {
    samples.iter().all(|&sample| sample == value)
}

/// Render notifies seen, as `(pre or post flags, status-independent)`.
static NOTIFIED: parking_lot::Mutex<Vec<u32>> = parking_lot::Mutex::new(Vec::new());

unsafe extern "C-unwind" fn record_notify(
    _context: *mut c_void,
    flags: *mut u32,
    _time: *const AudioTimeStamp,
    _bus: u32,
    _frames: u32,
    _data: *mut AudioBufferList,
) -> OSStatus {
    // SAFETY: the unit passes its own live flags.
    NOTIFIED.lock().push(unsafe { *flags });
    NO_ERR
}

#[test]
fn a_panic_in_process_fails_that_render_silently_and_later_ones_stay_silent() {
    let (instance, faults) = open();
    assert_eq!(instance.initialize(), NO_ERR);
    assert_eq!(
        instance.add_render_notify(Some(record_notify), std::ptr::null_mut()),
        NO_ERR
    );
    let mut list = HostList::with_memory(2, FRAMES as usize, 9.0);
    assert_eq!(render(&instance, 0.0, &mut list).0, NO_ERR);
    assert!(all(&list.channel(0), MARK));

    faults.panic_in_process.store(true, Ordering::Relaxed);
    NOTIFIED.lock().clear();
    let mut list = HostList::with_memory(2, FRAMES as usize, 9.0);
    let (status, flags) = render(&instance, 64.0, &mut list);
    assert_ne!(status, NO_ERR, "the host is told the render failed");
    assert!(all(&list.channel(0), 0.0) && all(&list.channel(1), 0.0));
    assert_ne!(flags & (1 << 4), 0, "and that its output is silence");
    let notified = std::mem::take(&mut *NOTIFIED.lock());
    assert_eq!(notified.len(), 2);
    assert_ne!(notified[0] & RENDER_PRE, 0);
    assert_ne!(notified[1] & RENDER_POST, 0);
    assert_ne!(
        notified[1] & RENDER_POST_ERROR,
        0,
        "post-render notifies hear of the error"
    );

    let calls = faults.process_calls();
    faults.panic_in_process.store(false, Ordering::Relaxed);
    let mut list = HostList::with_memory(2, FRAMES as usize, 9.0);
    assert_eq!(render(&instance, 128.0, &mut list).0, NO_ERR);
    assert!(all(&list.channel(0), 0.0));
    assert_eq!(faults.process_calls(), calls, "the processor isn't entered");

    // Re-initializing activates a new processor.
    assert_eq!(instance.uninitialize(), NO_ERR);
    assert_eq!(instance.initialize(), NO_ERR);
    let mut list = HostList::with_memory(2, FRAMES as usize, 9.0);
    assert_eq!(render(&instance, 192.0, &mut list).0, NO_ERR);
    assert!(all(&list.channel(0), MARK));
    instance.close();
}

#[test]
fn a_stream_format_is_refused_while_initialized() {
    let (instance, _faults) = open();
    let format_at = |rate: f64| crate::elements::float32_format(rate, 2);
    assert_eq!(
        set(
            &instance,
            kAudioUnitProperty_StreamFormat,
            kAudioUnitScope_Output,
            &format_at(48_000.0)
        ),
        NO_ERR
    );
    assert_eq!(
        instance.property_info(kAudioUnitProperty_StreamFormat, kAudioUnitScope_Output, 0),
        Ok((size_of::<AudioStreamBasicDescription>() as u32, true))
    );
    assert_eq!(instance.initialize(), NO_ERR);
    assert_eq!(
        set(
            &instance,
            kAudioUnitProperty_StreamFormat,
            kAudioUnitScope_Output,
            &format_at(96_000.0)
        ),
        kAudioUnitErr_Initialized
    );
    assert_eq!(
        set(
            &instance,
            kAudioUnitProperty_SampleRate,
            kAudioUnitScope_Output,
            &96_000.0_f64
        ),
        kAudioUnitErr_Initialized
    );
    assert_eq!(
        instance.property_info(kAudioUnitProperty_StreamFormat, kAudioUnitScope_Output, 0),
        Ok((size_of::<AudioStreamBasicDescription>() as u32, false)),
        "and reported as not writable"
    );
    assert_eq!(instance.sample_rate(), 48_000.0);
    // The format it already has is no change.
    assert_eq!(
        set(
            &instance,
            kAudioUnitProperty_StreamFormat,
            kAudioUnitScope_Output,
            &format_at(48_000.0)
        ),
        NO_ERR
    );
    assert_eq!(instance.uninitialize(), NO_ERR);
    assert_eq!(
        set(
            &instance,
            kAudioUnitProperty_StreamFormat,
            kAudioUnitScope_Output,
            &format_at(96_000.0)
        ),
        NO_ERR
    );
    instance.close();
}

unsafe extern "C-unwind" fn midi_out(
    _user_data: *mut c_void,
    _time: std::ptr::NonNull<AudioTimeStamp>,
    _port: u32,
    _packets: std::ptr::NonNull<MIDIPacketList>,
) -> OSStatus {
    NO_ERR
}

#[test]
fn the_midi_output_callback_outlives_uninitialize() {
    let (instance, _faults) = open();
    let callback = AUMIDIOutputCallbackStruct {
        midiOutputCallback: Some(midi_out),
        userData: 7 as *mut c_void,
    };
    assert_eq!(
        set(
            &instance,
            kAudioUnitProperty_MIDIOutputCallback,
            kAudioUnitScope_Global,
            &callback
        ),
        NO_ERR
    );
    assert_eq!(instance.initialize(), NO_ERR);
    assert_eq!(instance.uninitialize(), NO_ERR);
    assert_eq!(instance.initialize(), NO_ERR);
    let kept = instance.render_config.get().midi_callback;
    assert!(kept.midiOutputCallback.is_some());
    assert_eq!(kept.userData as usize, 7);
    instance.close();
    assert!(
        instance
            .render_config
            .get()
            .midi_callback
            .midiOutputCallback
            .is_none(),
        "closing the unit lets go of it"
    );
}

#[test]
fn a_slice_length_of_zero_or_beyond_the_limit_is_refused() {
    let (instance, _faults) = open();
    let set_frames = |frames: u32| {
        set(
            &instance,
            kAudioUnitProperty_MaximumFramesPerSlice,
            kAudioUnitScope_Global,
            &frames,
        )
    };
    assert_eq!(set_frames(0), kAudioUnitErr_InvalidPropertyValue);
    assert_eq!(
        set_frames(MAX_FRAMES_LIMIT + 1),
        kAudioUnitErr_InvalidPropertyValue
    );
    assert_eq!(set_frames(u32::MAX), kAudioUnitErr_InvalidPropertyValue);
    assert_eq!(set_frames(4096), NO_ERR);
    assert_eq!(instance.max_frames.load(Ordering::Acquire), 4096);
    instance.close();
}

#[test]
fn writes_to_two_read_only_properties_are_accepted() {
    let (instance, _faults) = open();
    for id in [
        kAudioUnitProperty_MIDIOutputCallbackInfo,
        kMusicDeviceProperty_SupportsStartStopNote,
    ] {
        assert_eq!(set(&instance, id, kAudioUnitScope_Global, &1u32), NO_ERR);
    }
    instance.close();
}

#[test]
fn a_render_callback_or_a_context_name_on_the_wrong_scope_is_refused() {
    let (instance, _faults) = open();
    let callback = RenderCallbackStruct {
        render: None,
        context: std::ptr::null_mut(),
    };
    assert_eq!(
        set(
            &instance,
            kAudioUnitProperty_SetRenderCallback,
            kAudioUnitScope_Output,
            &callback
        ),
        kAudioUnitErr_InvalidScope
    );
    assert_eq!(
        set(
            &instance,
            kAudioUnitProperty_SetRenderCallback,
            kAudioUnitScope_Input,
            &callback
        ),
        NO_ERR
    );
    assert_eq!(
        remove(
            &instance,
            kAudioUnitProperty_ContextName,
            kAudioUnitScope_Input
        ),
        kAudioUnitErr_InvalidScope
    );
    assert_eq!(
        remove(
            &instance,
            kAudioUnitProperty_ContextName,
            kAudioUnitScope_Global
        ),
        NO_ERR
    );
    instance.close();
}

/// Properties the listener below heard change.
static CHANGED: parking_lot::Mutex<Vec<u32>> = parking_lot::Mutex::new(Vec::new());

unsafe extern "C-unwind" fn record_change(
    _user_data: *mut c_void,
    _unit: AudioUnit,
    property: AudioUnitPropertyID,
    _scope: u32,
    _element: u32,
) {
    CHANGED.lock().push(property);
}

#[test]
fn a_dirty_state_is_announced_as_class_info_and_preset() {
    let (instance, _faults) = open();
    for property in [
        kAudioUnitProperty_ClassInfo,
        kAudioUnitProperty_PresentPreset,
        kAudioUnitProperty_ContextName,
    ] {
        instance.add_listener(property, Some(record_change), std::ptr::null_mut());
    }
    CHANGED.lock().clear();
    instance
        .engine
        .requests
        .mark_dirty
        .store(true, Ordering::Release);
    instance.mark_dirty_when_gestures_end();
    assert_eq!(
        std::mem::take(&mut *CHANGED.lock()),
        [
            kAudioUnitProperty_ClassInfo,
            kAudioUnitProperty_PresentPreset
        ]
    );

    // With a gesture open the notification waits.
    instance.engine.open_gestures.store(1, Ordering::Release);
    instance
        .engine
        .requests
        .mark_dirty
        .store(true, Ordering::Release);
    instance.mark_dirty_when_gestures_end();
    assert!(CHANGED.lock().is_empty());
    instance.engine.open_gestures.store(0, Ordering::Release);
    instance.mark_dirty_when_gestures_end();
    assert_eq!(CHANGED.lock().len(), 2);

    // Removing the context name is announced like setting it.
    CHANGED.lock().clear();
    remove(
        &instance,
        kAudioUnitProperty_ContextName,
        kAudioUnitScope_Global,
    );
    assert_eq!(*CHANGED.lock(), [kAudioUnitProperty_ContextName]);
    instance.close();
}

#[test]
fn closing_a_unit_does_not_wait_for_a_main_thread_that_never_closes_its_editor() {
    use nova_format_runtime::testing::EditorCall;

    let (entry, faults, description) = fault_entry();
    faults.has_editor.store(true, Ordering::Relaxed);
    let instance = Instance::create(entry, 0, description, std::ptr::null_mut())
        .expect("the fault-test plugin");
    // An editor the host opened and never closed. The test harness's main thread runs no
    // run loop, as a host's doesn't while it waits for the thread closing the unit.
    instance.editor_open.store(true, Ordering::Release);
    instance.close();
    assert!(!instance.editor_open.load(Ordering::Acquire));
    assert_eq!(faults.editor.calls(), [EditorCall::Destroy]);
}

#[test]
fn bypass_is_no_property_of_a_plugin_without_a_bypass_parameter() {
    let (instance, _faults) = open();
    assert_eq!(
        set(
            &instance,
            kAudioUnitProperty_BypassEffect,
            kAudioUnitScope_Global,
            &1u32
        ),
        kAudioUnitErr_InvalidProperty
    );
    assert!(!instance.engine.bypass.load(Ordering::Acquire));
    instance.close();
}

unsafe extern "C-unwind" fn no_input(
    _context: *mut c_void,
    _flags: *mut u32,
    _time: *const AudioTimeStamp,
    _bus: u32,
    _frames: u32,
    _data: *mut AudioBufferList,
) -> OSStatus {
    NO_ERR
}

#[test]
fn a_connection_whose_format_is_refused_leaves_the_input_its_source() {
    use crate::render::InputSource;

    let (instance, _faults) = open();
    let callback = RenderCallbackStruct {
        render: Some(no_input),
        context: std::ptr::null_mut(),
    };
    assert_eq!(
        set(
            &instance,
            kAudioUnitProperty_SetRenderCallback,
            kAudioUnitScope_Input,
            &callback
        ),
        NO_ERR
    );
    // Never called: the connection is refused for its format before the source is.
    let connection = AudioUnitConnection {
        sourceAudioUnit: std::ptr::dangling_mut(),
        sourceOutputNumber: 0,
        destInputNumber: 0,
    };
    let five_channels = nova_au_common::elements::float32_format(44_100.0, 5);
    assert_eq!(
        instance.connect(connection, five_channels),
        Err(kAudioUnitErr_FormatNotSupported)
    );
    assert!(matches!(
        instance.source(0),
        InputSource::Callback { context, .. } if context.is_null()
    ));
    assert!(!instance.with_host(|host| host.buses.inputs[0].connected));

    let stereo = nova_au_common::elements::float32_format(44_100.0, 2);
    assert_eq!(instance.connect(connection, stereo), Ok(()));
    assert!(matches!(instance.source(0), InputSource::Connection(_)));
    assert!(instance.with_host(|host| host.buses.inputs[0].connected));
    instance.close();
}

#[test]
fn a_property_read_into_a_short_buffer_is_cut_to_it() {
    let (instance, _faults) = open();
    // The stream format's first field is its sample rate; the rest doesn't fit.
    let mut buffer = [0xa5u8; 16];
    let mut size = 8u32;
    // SAFETY: the test's own buffer, larger than the size it states, and its size.
    let status = unsafe {
        instance.get_property(
            kAudioUnitProperty_StreamFormat,
            kAudioUnitScope_Output,
            0,
            buffer.as_mut_ptr().cast(),
            &mut size,
        )
    };
    assert_eq!(status, NO_ERR);
    assert_eq!(size, 8);
    assert_eq!(buffer[..8], 44_100f64.to_ne_bytes());
    assert_eq!(buffer[8..], [0xa5; 8], "nothing past the size given");
    instance.close();
}
