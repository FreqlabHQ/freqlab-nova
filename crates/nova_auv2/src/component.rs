//! The component's C entry: the factory function `Info.plist` names, the
//! `AudioComponentPlugInInterface` it returns (`Open`, `Close`, `Lookup`), and one
//! function per selector, each forwarding to the instance behind a panic guard.
//!
//! Every unit answers the base unit's selectors; units that take MIDI (instruments, MIDI
//! effects and MIDI processors) also the MusicDevice notes and MIDI 1.0, SysEx and MIDI
//! event lists, as `AUMusicDeviceFactory` does for them. The wrapper builds offered those to
//! plain effects too, and auval warned that an `aufx` implemented `MusicDeviceMIDIEvent`.

use std::ffi::c_void;
use std::sync::Arc;

use crate::guard_status;
use crate::instance::Instance;
use crate::sys::*;
use nova_au_common::entry::AuEntry;

/// One opened component: the interface AudioToolbox calls through first, then ours.
#[repr(C)]
struct Component {
    interface: AudioComponentPlugInInterface,
    entry: &'static AuEntry,
    plugin_index: usize,
    description: AudioComponentDescription,
    instance: Option<Arc<Instance>>,
}

/// `AudioComponentFactoryFunction`: a new, unopened component for the plugin the
/// description names, or null when the binary has no such plugin.
pub fn factory(entry: &'static AuEntry, description: *const c_void) -> *mut c_void {
    crate::guard("au factory", std::ptr::null_mut(), || {
        if description.is_null() {
            return std::ptr::null_mut();
        }
        // SAFETY: AudioToolbox's description for the call.
        let description = unsafe { *description.cast::<AudioComponentDescription>() };
        let Some(plugin_index) = entry.find(&description) else {
            log::warn!(
                "au: no plugin for {}/{}/{}",
                crate::sys::four_cc(description.componentType),
                crate::sys::four_cc(description.componentSubType),
                crate::sys::four_cc(description.componentManufacturer)
            );
            return std::ptr::null_mut();
        };
        let component = Box::new(Component {
            interface: AudioComponentPlugInInterface {
                Open: open,
                Close: close,
                Lookup: if takes_midi(description.componentType) {
                    lookup_with_midi
                } else {
                    lookup
                },
                reserved: std::ptr::null_mut(),
            },
            entry,
            plugin_index,
            description,
            instance: None,
        });
        Box::into_raw(component).cast()
    })
}

/// The instance of an opened component.
///
/// # Safety
///
/// `this` must be a component `factory` made, not yet closed.
unsafe fn instance<'a>(this: *mut c_void) -> Option<&'a Arc<Instance>> {
    // SAFETY: guaranteed by the caller.
    unsafe { this.cast::<Component>().as_ref() }.and_then(|component| component.instance.as_ref())
}

unsafe extern "C-unwind" fn open(
    this: std::ptr::NonNull<c_void>,
    unit: AudioComponentInstance,
) -> OSStatus {
    guard_status("au Open", || {
        // SAFETY: AudioToolbox opens the component `factory` made.
        let component = unsafe { &mut *this.as_ptr().cast::<Component>() };
        match Instance::create(
            component.entry,
            component.plugin_index,
            component.description,
            unit,
        ) {
            Some(instance) => {
                component.instance = Some(instance);
                NO_ERR
            }
            None => kAudioUnitErr_FailedInitialization,
        }
    })
}

unsafe extern "C-unwind" fn close(this: std::ptr::NonNull<c_void>) -> OSStatus {
    guard_status("au Close", || {
        // SAFETY: AudioToolbox closes the component `factory` made, once; it's ours again.
        let component = unsafe { Box::from_raw(this.as_ptr().cast::<Component>()) };
        if let Some(instance) = &component.instance {
            instance.close();
        }
        drop(component);
        NO_ERR
    })
}

/// Turns a selector's function into the `AudioComponentMethod` AudioToolbox casts back.
macro_rules! method {
    ($function:expr) => {
        // SAFETY: AudioToolbox calls the function with the selector's own signature.
        Some(unsafe {
            std::mem::transmute::<
                *const (),
                unsafe extern "C-unwind" fn(std::ptr::NonNull<c_void>, ...) -> OSStatus,
            >($function as *const ())
        })
    };
}

/// Whether units of this type take MIDI: instruments, MIDI-controlled effects and MIDI
/// processors (an effect that takes MIDI is an `aumf`).
fn takes_midi(component_type: u32) -> bool {
    matches!(
        component_type,
        kAudioUnitType_MusicDevice | kAudioUnitType_MusicEffect | kAudioUnitType_MIDIProcessor
    )
}

/// The selectors of a unit that takes MIDI: the base unit's, notes and MIDI.
unsafe extern "C-unwind" fn lookup_with_midi(selector: i16) -> AudioComponentMethod {
    match i32::from(selector) as u32 {
        kMusicDeviceMIDIEventSelect => method!(midi_event),
        kMusicDeviceSysExSelect => method!(sysex),
        kMusicDeviceMIDIEventListSelect => method!(midi_event_list),
        kMusicDeviceStartNoteSelect => method!(start_note),
        kMusicDeviceStopNoteSelect => method!(stop_note),
        // SAFETY: the same selector table.
        _ => unsafe { lookup(selector) },
    }
}

/// The base unit's selectors.
unsafe extern "C-unwind" fn lookup(selector: i16) -> AudioComponentMethod {
    match i32::from(selector) as u32 {
        kAudioUnitInitializeSelect => method!(initialize),
        kAudioUnitUninitializeSelect => method!(uninitialize),
        kAudioUnitGetPropertyInfoSelect => method!(get_property_info),
        kAudioUnitGetPropertySelect => method!(get_property),
        kAudioUnitSetPropertySelect => method!(set_property),
        kAudioUnitAddPropertyListenerSelect => method!(add_property_listener),
        kAudioUnitRemovePropertyListenerSelect => method!(remove_property_listener),
        kAudioUnitRemovePropertyListenerWithUserDataSelect => {
            method!(remove_property_listener_with_user_data)
        }
        kAudioUnitAddRenderNotifySelect => method!(add_render_notify),
        kAudioUnitRemoveRenderNotifySelect => method!(remove_render_notify),
        kAudioUnitGetParameterSelect => method!(get_parameter),
        kAudioUnitSetParameterSelect => method!(set_parameter),
        kAudioUnitScheduleParametersSelect => method!(schedule_parameters),
        kAudioUnitRenderSelect => method!(render),
        kAudioUnitResetSelect => method!(reset),
        _ => None,
    }
}

/// An opened component's instance, or `kAudioUnitErr_Uninitialized` (the unit is gone or
/// never opened).
macro_rules! with_instance {
    ($this:expr, |$instance:ident| $body:expr) => {
        // SAFETY: AudioToolbox passes the component `factory` made.
        match unsafe { instance($this) } {
            Some($instance) => $body,
            None => kAudioUnitErr_Uninitialized,
        }
    };
}

unsafe extern "C-unwind" fn initialize(this: *mut c_void) -> OSStatus {
    guard_status("au Initialize", || {
        with_instance!(this, |instance| instance.initialize())
    })
}

unsafe extern "C-unwind" fn uninitialize(this: *mut c_void) -> OSStatus {
    guard_status("au Uninitialize", || {
        with_instance!(this, |instance| instance.uninitialize())
    })
}

unsafe extern "C-unwind" fn get_property_info(
    this: *mut c_void,
    id: u32,
    scope: u32,
    element: u32,
    size: *mut u32,
    writable: *mut u8,
) -> OSStatus {
    guard_status("au GetPropertyInfo", || {
        with_instance!(this, |instance| {
            let _host = instance.enter();
            // Zeros on failure: auval reads the size whatever the result.
            let (result, (found_size, found_writable)) =
                match instance.property_info(id, scope, element) {
                    Ok(info) => (NO_ERR, info),
                    Err(status) => (status, (0, false)),
                };
            if !size.is_null() {
                // SAFETY: the host's out pointer.
                unsafe { *size = found_size };
            }
            if !writable.is_null() {
                // SAFETY: as above.
                unsafe { *writable = u8::from(found_writable) };
            }
            result
        })
    })
}

unsafe extern "C-unwind" fn get_property(
    this: *mut c_void,
    id: u32,
    scope: u32,
    element: u32,
    data: *mut c_void,
    size: *mut u32,
) -> OSStatus {
    guard_status("au GetProperty", || {
        with_instance!(this, |instance| {
            let _host = instance.enter();
            // SAFETY: the host's arguments for the selector, as AudioToolbox passes
            // them on: pointers null or live for the call, sizes as stated.
            unsafe { instance.get_property(id, scope, element, data, size) }
        })
    })
}

unsafe extern "C-unwind" fn set_property(
    this: *mut c_void,
    id: u32,
    scope: u32,
    element: u32,
    data: *const c_void,
    size: u32,
) -> OSStatus {
    guard_status("au SetProperty", || {
        with_instance!(this, |instance| {
            let _host = instance.enter();
            // SAFETY: the host's arguments for the selector, as AudioToolbox passes
            // them on: pointers null or live for the call, sizes as stated.
            unsafe { instance.set_property(id, scope, element, data, size) }
        })
    })
}

unsafe extern "C-unwind" fn add_property_listener(
    this: *mut c_void,
    id: u32,
    proc: Option<PropertyListener>,
    user_data: *mut c_void,
) -> OSStatus {
    guard_status("au AddPropertyListener", || {
        with_instance!(this, |instance| {
            let _host = instance.enter();
            instance.add_listener(id, proc, user_data)
        })
    })
}

unsafe extern "C-unwind" fn remove_property_listener(
    this: *mut c_void,
    id: u32,
    proc: Option<PropertyListener>,
) -> OSStatus {
    guard_status("au RemovePropertyListener", || {
        with_instance!(this, |instance| {
            let _host = instance.enter();
            instance.remove_listener(id, proc, None)
        })
    })
}

unsafe extern "C-unwind" fn remove_property_listener_with_user_data(
    this: *mut c_void,
    id: u32,
    proc: Option<PropertyListener>,
    user_data: *mut c_void,
) -> OSStatus {
    guard_status("au RemovePropertyListenerWithUserData", || {
        with_instance!(this, |instance| {
            let _host = instance.enter();
            instance.remove_listener(id, proc, Some(user_data))
        })
    })
}

unsafe extern "C-unwind" fn add_render_notify(
    this: *mut c_void,
    proc: Option<RenderCallback>,
    user_data: *mut c_void,
) -> OSStatus {
    guard_status("au AddRenderNotify", || {
        with_instance!(this, |instance| instance.add_render_notify(proc, user_data))
    })
}

unsafe extern "C-unwind" fn remove_render_notify(
    this: *mut c_void,
    proc: Option<RenderCallback>,
    user_data: *mut c_void,
) -> OSStatus {
    guard_status("au RemoveRenderNotify", || {
        with_instance!(this, |instance| instance
            .remove_render_notify(proc, user_data))
    })
}

unsafe extern "C-unwind" fn get_parameter(
    this: *mut c_void,
    id: u32,
    scope: u32,
    element: u32,
    value: *mut f32,
) -> OSStatus {
    guard_status("au GetParameter", || {
        with_instance!(this, |instance| {
            // SAFETY: the host's out pointer for the selector, null or live.
            unsafe { instance.get_parameter(id, scope, element, value) }
        })
    })
}

unsafe extern "C-unwind" fn set_parameter(
    this: *mut c_void,
    id: u32,
    scope: u32,
    element: u32,
    value: f32,
    offset: u32,
) -> OSStatus {
    guard_status("au SetParameter", || {
        with_instance!(this, |instance| instance
            .set_parameter(id, scope, element, value, offset))
    })
}

unsafe extern "C-unwind" fn schedule_parameters(
    this: *mut c_void,
    events: *const ParameterEvent,
    count: u32,
) -> OSStatus {
    guard_status("au ScheduleParameters", || {
        with_instance!(this, |instance| {
            // SAFETY: the host's arguments for the selector, as AudioToolbox passes
            // them on: pointers null or live for the call, sizes as stated.
            unsafe { instance.schedule_parameters(events, count) }
        })
    })
}

unsafe extern "C-unwind" fn render(
    this: *mut c_void,
    flags: *mut u32,
    time: *const AudioTimeStamp,
    bus: u32,
    frames: u32,
    data: *mut AudioBufferList,
) -> OSStatus {
    guard_status("au Render", || {
        with_instance!(this, |instance| {
            if time.is_null() || data.is_null() {
                return PARAM_ERR;
            }
            let mut local = 0u32;
            // SAFETY: the host's flags (or our own when it passes none) and timestamp.
            let flags = unsafe { flags.as_mut() }.unwrap_or(&mut local);
            // SAFETY: the host's timestamp and buffer list, checked non-null above and
            // live for the call as `AudioUnitRender` requires of its caller.
            unsafe { instance.render(flags, &*time, bus, frames, data) }
        })
    })
}

unsafe extern "C-unwind" fn reset(this: *mut c_void, _scope: u32, _element: u32) -> OSStatus {
    guard_status("au Reset", || {
        with_instance!(this, |instance| instance.reset())
    })
}

unsafe extern "C-unwind" fn midi_event(
    this: *mut c_void,
    status: u32,
    data1: u32,
    data2: u32,
    offset: u32,
) -> OSStatus {
    guard_status("au MIDIEvent", || {
        with_instance!(this, |instance| instance
            .midi_event(status, data1, data2, offset))
    })
}

unsafe extern "C-unwind" fn sysex(this: *mut c_void, data: *const u8, length: u32) -> OSStatus {
    guard_status("au SysEx", || {
        with_instance!(this, |instance| {
            // SAFETY: the host's arguments for the selector, as AudioToolbox passes
            // them on: pointers null or live for the call, sizes as stated.
            unsafe { instance.sysex(data, length) }
        })
    })
}

unsafe extern "C-unwind" fn midi_event_list(
    this: *mut c_void,
    offset: u32,
    list: *const MIDIEventList,
) -> OSStatus {
    guard_status("au MIDIEventList", || {
        with_instance!(this, |instance| {
            // SAFETY: the host's arguments for the selector, as AudioToolbox passes
            // them on: pointers null or live for the call, sizes as stated.
            unsafe { instance.midi_event_list(offset, list) }
        })
    })
}

unsafe extern "C-unwind" fn start_note(
    this: *mut c_void,
    _instrument: u32,
    group: u32,
    note_id: *mut u32,
    offset: u32,
    params: *const MusicDeviceNoteParams,
) -> OSStatus {
    guard_status("au StartNote", || {
        with_instance!(this, |instance| {
            // SAFETY: the host's note parameters for the call.
            let Some(params) = (unsafe { params.as_ref() }) else {
                return PARAM_ERR;
            };
            // SAFETY: the host's arguments for the selector, as AudioToolbox passes
            // them on: pointers null or live for the call, sizes as stated.
            unsafe { instance.start_note(group, note_id, offset, params.mPitch, params.mVelocity) }
        })
    })
}

unsafe extern "C-unwind" fn stop_note(
    this: *mut c_void,
    group: u32,
    note_id: u32,
    offset: u32,
) -> OSStatus {
    guard_status("au StopNote", || {
        with_instance!(this, |instance| instance.stop_note(group, note_id, offset))
    })
}
