//! The two Objective-C classes a Nova AUv3 registers at run time: the `AUAudioUnit` subclass
//! that is the unit, and the `AUViewController` subclass that is the extension's principal
//! class (the `AUAudioUnitFactory` that makes units, and the editor's view controller).
//!
//! Both are named from the prefix `nova_build` gives the binary (`NOVA_AUV3_CLASS_PREFIX`,
//! the bundle identifier and version), which the extension's `Info.plist` names too: the
//! Objective-C runtime keeps the first class of a name, and two Nova units can share a
//! process when a host loads them in process.
//!
//! Every method catches panics: a panic must never unwind into AudioToolbox or the host.

use std::ffi::{CString, c_void};
use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock};

use block2::RcBlock;
use nova_au_common::entry::AuEntry;
use nova_au_common::{guard, guard_status};
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, AnyProtocol, Bool, ClassBuilder, Sel};
use objc2::{ClassType, msg_send, sel};
use objc2_audio_toolbox::{AUAudioUnit, AUAudioUnitBus, AUAudioUnitPreset};
use objc2_core_foundation::CFType;
use objc2_foundation::{NSArray, NSError, NSNumber, NSString};

use crate::sys::*;
use crate::unit::Unit;

pub(crate) struct Classes {
    /// The unit class the view controller makes units of.
    pub(crate) unit: &'static AnyClass,
}

static ENTRY: OnceLock<&'static AuEntry> = OnceLock::new();
static CLASSES: OnceLock<Classes> = OnceLock::new();

const UNIT_IVAR: &std::ffi::CStr = c"novaUnit";

/// The name of the extension's principal class for a class prefix.
pub(crate) fn view_controller_name(prefix: &str) -> String {
    format!("{prefix}_ViewController")
}

/// Registers the extension's classes for `entry`, once per process.
pub(crate) fn register(entry: &'static AuEntry, prefix: &str) -> Option<&'static Classes> {
    let _ = ENTRY.set(entry);
    if let Some(classes) = CLASSES.get() {
        return Some(classes);
    }
    // Without them the buses are the base classes': no layout tags, a fixed count.
    if !crate::buses::register(prefix) {
        log::warn!("auv3: the bus classes were not registered");
    }
    let unit = unit_class(&format!("{prefix}_Unit"))?;
    crate::view::view_controller_class(&view_controller_name(prefix))?;
    Some(CLASSES.get_or_init(|| Classes { unit }))
}

pub(crate) fn classes() -> Option<&'static Classes> {
    CLASSES.get()
}

/// The editor size of the binary's first plugin, before any unit exists.
pub(crate) fn default_editor_size() -> Option<nova_plugin_api::GuiSize> {
    let entry = ENTRY.get()?;
    let id = entry.descriptor(0)?.id;
    entry.editor_size(id)
}

fn unit_class(name: &str) -> Option<&'static AnyClass> {
    let name = CString::new(name).ok()?;
    if let Some(existing) = AnyClass::get(&name) {
        return Some(existing);
    }
    let mut builder = ClassBuilder::new(&name, AUAudioUnit::class())?;
    builder.add_ivar::<*mut c_void>(UNIT_IVAR);
    // SAFETY: each function has the signature of the method it implements.
    unsafe {
        builder.add_method(
            sel!(initWithComponentDescription:options:error:),
            init as unsafe extern "C-unwind" fn(_, _, _, _, _) -> _,
        );
        builder.add_method(sel!(dealloc), dealloc as unsafe extern "C-unwind" fn(_, _));
        builder.add_method(
            sel!(inputBusses),
            input_busses as unsafe extern "C-unwind" fn(_, _) -> _,
        );
        builder.add_method(
            sel!(outputBusses),
            output_busses as unsafe extern "C-unwind" fn(_, _) -> _,
        );
        builder.add_method(
            sel!(internalRenderBlock),
            internal_render_block as unsafe extern "C-unwind" fn(_, _) -> _,
        );
        builder.add_method(
            sel!(allocateRenderResourcesAndReturnError:),
            allocate as unsafe extern "C-unwind" fn(_, _, _) -> _,
        );
        builder.add_method(
            sel!(deallocateRenderResources),
            deallocate as unsafe extern "C-unwind" fn(_, _),
        );
        builder.add_method(sel!(reset), reset as unsafe extern "C-unwind" fn(_, _));
        builder.add_method(
            sel!(fullState),
            full_state as unsafe extern "C-unwind" fn(_, _) -> _,
        );
        builder.add_method(
            sel!(setFullState:),
            set_full_state as unsafe extern "C-unwind" fn(_, _, _),
        );
        builder.add_method(
            sel!(factoryPresets),
            factory_presets as unsafe extern "C-unwind" fn(_, _) -> _,
        );
        builder.add_method(
            sel!(currentPreset),
            current_preset as unsafe extern "C-unwind" fn(_, _) -> _,
        );
        builder.add_method(
            sel!(setCurrentPreset:),
            set_current_preset as unsafe extern "C-unwind" fn(_, _, _),
        );
        builder.add_method(
            sel!(userPresets),
            user_presets as unsafe extern "C-unwind" fn(_, _) -> _,
        );
        builder.add_method(
            sel!(supportsUserPresets),
            supports_user_presets as unsafe extern "C-unwind" fn(_, _) -> _,
        );
        builder.add_method(
            sel!(channelCapabilities),
            channel_capabilities as unsafe extern "C-unwind" fn(_, _) -> _,
        );
        builder.add_method(
            sel!(latency),
            latency as unsafe extern "C-unwind" fn(_, _) -> _,
        );
        builder.add_method(
            sel!(tailTime),
            tail_time as unsafe extern "C-unwind" fn(_, _) -> _,
        );
        builder.add_method(
            sel!(shouldBypassEffect),
            should_bypass as unsafe extern "C-unwind" fn(_, _) -> _,
        );
        builder.add_method(
            sel!(setShouldBypassEffect:),
            set_should_bypass as unsafe extern "C-unwind" fn(_, _, _),
        );
        builder.add_method(
            sel!(canProcessInPlace),
            can_process_in_place as unsafe extern "C-unwind" fn(_, _) -> _,
        );
        builder.add_method(
            sel!(setRenderingOffline:),
            set_rendering_offline as unsafe extern "C-unwind" fn(_, _, _),
        );
        builder.add_method(
            sel!(supportsMPE),
            supports_mpe as unsafe extern "C-unwind" fn(_, _) -> _,
        );
        builder.add_method(
            sel!(AudioUnitMIDIProtocol),
            midi_protocol as unsafe extern "C-unwind" fn(_, _) -> _,
        );
        builder.add_method(
            sel!(MIDIOutputNames),
            midi_output_names as unsafe extern "C-unwind" fn(_, _) -> _,
        );
        builder.add_method(
            sel!(virtualMIDICableCount),
            virtual_midi_cable_count as unsafe extern "C-unwind" fn(_, _) -> _,
        );
        builder.add_method(
            sel!(renderContextObserver),
            render_context_observer as unsafe extern "C-unwind" fn(_, _) -> _,
        );
        builder.add_method(
            sel!(providesUserInterface),
            provides_user_interface as unsafe extern "C-unwind" fn(_, _) -> _,
        );
        builder.add_method(
            sel!(setContextName:),
            set_context_name as unsafe extern "C-unwind" fn(_, _, _),
        );
        builder.add_method(
            sel!(parametersForOverviewWithCount:),
            parameters_for_overview as unsafe extern "C-unwind" fn(_, _, _) -> _,
        );
        builder.add_method(
            sel!(shouldChangeToFormat:forBus:),
            should_change_to_format as unsafe extern "C-unwind" fn(_, _, _, _) -> _,
        );
        builder.add_method(
            sel!(supportedViewConfigurations:),
            supported_view_configurations as unsafe extern "C-unwind" fn(_, _, _) -> _,
        );
        builder.add_method(
            sel!(selectViewConfiguration:),
            select_view_configuration as unsafe extern "C-unwind" fn(_, _, _),
        );
    }
    Some(builder.register())
}

/// The unit an object of the unit class holds, as a new strong reference.
///
/// # Safety
///
/// `object` must be an instance of the unit class.
pub(crate) unsafe fn unit_of(object: &AnyObject) -> Option<Arc<Unit>> {
    let ivar = object.class().instance_variable(UNIT_IVAR)?;
    // SAFETY: the ivar was added as a pointer; it holds a leaked Arc or null.
    unsafe {
        let pointer = *ivar.load::<*mut c_void>(object);
        if pointer.is_null() {
            return None;
        }
        Arc::increment_strong_count(pointer.cast::<Unit>());
        Some(Arc::from_raw(pointer.cast::<Unit>()))
    }
}

/// # Safety
///
/// As [`unit_of`].
unsafe fn set_unit(object: &AnyObject, unit: Option<Arc<Unit>>) {
    let Some(ivar) = object.class().instance_variable(UNIT_IVAR) else {
        return;
    };
    // SAFETY: as in `unit_of`.
    unsafe {
        let slot = ivar.load_ptr::<*mut c_void>(object);
        let old = std::mem::replace(
            &mut *slot,
            unit.map_or(std::ptr::null_mut(), |unit| {
                Arc::into_raw(unit).cast_mut().cast()
            }),
        );
        if !old.is_null() {
            drop(Arc::from_raw(old.cast::<Unit>()));
        }
    }
}

/// Fills a host's `NSError **` with an `OSStatus`.
fn set_error(error: *mut *mut NSError, status: OSStatus) {
    if error.is_null() {
        return;
    }
    // SAFETY: an `NSOSStatusErrorDomain` error, autoreleased into the host's pointer.
    unsafe {
        let made = NSError::errorWithDomain_code_userInfo(
            objc2_foundation::NSOSStatusErrorDomain,
            status as isize,
            None,
        );
        *error = Retained::autorelease_ptr(made);
    }
}

// The unit's methods.

unsafe extern "C-unwind" fn init(
    this: *mut AnyObject,
    _sel: Sel,
    description: AudioComponentDescription,
    options: u32,
    error: *mut *mut NSError,
) -> *mut AnyObject {
    // SAFETY: AUAudioUnit's designated initialiser, on the object being initialised.
    let this: *mut AnyObject = unsafe {
        msg_send![super(&*this, AUAudioUnit::class()), initWithComponentDescription: description, options: options, error: error]
    };
    if this.is_null() {
        return this;
    }
    let made = guard("auv3 initWithComponentDescription", false, || {
        // SAFETY: the object just initialised.
        let object = unsafe { &*this };
        let Some(entry) = ENTRY.get() else {
            return false;
        };
        let Some(index) = entry.find(&description) else {
            log::warn!("auv3: no plugin answers this component description");
            return false;
        };
        let Some(unit) = Unit::create(entry, index, description) else {
            return false;
        };
        unit.object.store(this, Ordering::Release);
        // SAFETY: our own object.
        unsafe { set_unit(object, Some(unit.clone())) };
        unit.attach(object)
    });
    if !made {
        set_error(error, kAudioUnitErr_FailedInitialization);
        // SAFETY: the failed initialiser releases the object it was given.
        unsafe {
            let _: () = msg_send![this, release];
        }
        return std::ptr::null_mut();
    }
    this
}

unsafe extern "C-unwind" fn dealloc(this: *mut AnyObject, _sel: Sel) {
    guard("auv3 dealloc", (), || {
        // SAFETY: the runtime releases one of our objects.
        let object = unsafe { &*this };
        // SAFETY: as above.
        if let Some(unit) = unsafe { unit_of(object) } {
            unit.close();
            // SAFETY: as above.
            unsafe { set_unit(object, None) };
        }
    });
    // SAFETY: AUAudioUnit's own dealloc, last.
    unsafe {
        let _: () = msg_send![super(&*this, AUAudioUnit::class()), dealloc];
    }
}

macro_rules! unit_method {
    ($name:literal, $this:ident, $fallback:expr, |$unit:ident, $object:ident| $body:expr) => {
        guard(concat!("auv3 ", $name), $fallback, || {
            // SAFETY: the runtime calls our methods with one of our objects.
            let $object: &AnyObject = unsafe { &*$this };
            // SAFETY: as above.
            match unsafe { unit_of($object) } {
                Some($unit) => $body,
                None => $fallback,
            }
        })
    };
}

unsafe extern "C-unwind" fn input_busses(this: *mut AnyObject, _sel: Sel) -> *mut AnyObject {
    unit_method!(
        "inputBusses",
        this,
        std::ptr::null_mut(),
        |unit, _object| unit.bus_array(true)
    )
}

unsafe extern "C-unwind" fn output_busses(this: *mut AnyObject, _sel: Sel) -> *mut AnyObject {
    unit_method!(
        "outputBusses",
        this,
        std::ptr::null_mut(),
        |unit, _object| unit.bus_array(false)
    )
}

unsafe extern "C-unwind" fn internal_render_block(
    this: *mut AnyObject,
    _sel: Sel,
) -> BlockPtr<InternalRender> {
    unit_method!(
        "internalRenderBlock",
        this,
        std::ptr::null_mut(),
        |unit, _object| unit.render_block_ptr()
    )
}

unsafe extern "C-unwind" fn allocate(
    this: *mut AnyObject,
    _sel: Sel,
    error: *mut *mut NSError,
) -> Bool {
    // SAFETY: the base class allocates first, as Apple asks of subclasses.
    let allocated: Bool = unsafe {
        msg_send![super(&*this, AUAudioUnit::class()), allocateRenderResourcesAndReturnError: error]
    };
    if !allocated.as_bool() {
        return allocated;
    }
    let status = unit_method!(
        "allocateRenderResources",
        this,
        kAudioUnitErr_FailedInitialization,
        |unit, object| { unit.allocate_from(object) }
    );
    if status == NO_ERR {
        return Bool::YES;
    }
    set_error(error, status);
    // SAFETY: as above: what the base class allocated goes again.
    unsafe {
        let _: () = msg_send![
            super(&*this, AUAudioUnit::class()),
            deallocateRenderResources
        ];
    }
    Bool::NO
}

unsafe extern "C-unwind" fn deallocate(this: *mut AnyObject, _sel: Sel) {
    unit_method!("deallocateRenderResources", this, (), |unit, _object| unit
        .deallocate());
    // SAFETY: the base class's own, after ours.
    unsafe {
        let _: () = msg_send![
            super(&*this, AUAudioUnit::class()),
            deallocateRenderResources
        ];
    }
}

unsafe extern "C-unwind" fn reset(this: *mut AnyObject, _sel: Sel) {
    unit_method!("reset", this, (), |unit, _object| unit.engine.reset());
    // SAFETY: the base class's own.
    unsafe {
        let _: () = msg_send![super(&*this, AUAudioUnit::class()), reset];
    }
}

unsafe extern "C-unwind" fn full_state(this: *mut AnyObject, _sel: Sel) -> *mut AnyObject {
    let state = unit_method!("fullState", this, None, |unit, _object| {
        let _host = unit.enter();
        unit.full_state()
    });
    match state {
        // SAFETY: a CFDictionary is an NSDictionary (toll-free bridged); returned
        // autoreleased, as a getter returns.
        Some(state) => unsafe {
            let dictionary = objc2_core_foundation::CFRetained::into_raw(state);
            Retained::from_raw(dictionary.as_ptr().cast::<AnyObject>())
                .map_or(std::ptr::null_mut(), Retained::autorelease_return)
        },
        None => std::ptr::null_mut(),
    }
}

unsafe extern "C-unwind" fn set_full_state(this: *mut AnyObject, _sel: Sel, state: *mut AnyObject) {
    if state.is_null() {
        return;
    }
    unit_method!("setFullState", this, (), |unit, _object| {
        let _host = unit.enter();
        // SAFETY: an NSDictionary is a CFDictionary (toll-free bridged), for the call.
        let state = unsafe { &*state.cast::<CFType>() };
        if let Err(error) = unit.set_full_state(state) {
            log::warn!("auv3: a state was not restored: {error}");
        }
    });
}

unsafe extern "C-unwind" fn factory_presets(this: *mut AnyObject, _sel: Sel) -> *mut AnyObject {
    unit_method!(
        "factoryPresets",
        this,
        std::ptr::null_mut(),
        |unit, _object| {
            Retained::autorelease_return(Retained::into_super(Retained::into_super(
                unit.factory_presets(),
            )))
            .cast()
        }
    )
}

unsafe extern "C-unwind" fn current_preset(this: *mut AnyObject, _sel: Sel) -> *mut AnyObject {
    unit_method!(
        "currentPreset",
        this,
        std::ptr::null_mut(),
        |unit, _object| {
            unit.current_preset()
                .map_or(std::ptr::null_mut(), |preset| {
                    Retained::autorelease_return(preset).cast()
                })
        }
    )
}

unsafe extern "C-unwind" fn set_current_preset(
    this: *mut AnyObject,
    _sel: Sel,
    preset: *mut AnyObject,
) {
    unit_method!("setCurrentPreset", this, (), |unit, object| {
        // SAFETY: the host's `AUAudioUnitPreset`, or nil.
        let Some((number, name)) = (unsafe { crate::state::read_preset(preset) }) else {
            return;
        };
        let _host = unit.enter();
        if number >= 0 {
            unit.load_factory_preset(number);
            return;
        }
        if unit.load_plugin_user_preset(number, &name) {
            return;
        }
        // A user preset: its state is the base class's to read, when it keeps the preset.
        // SAFETY: `-[AUAudioUnit userPresets]` on our live object's base class answers
        // nil or an array of `AUAudioUnitPreset`s, read with `count` and
        // `objectAtIndex:` below its count.
        let kept: Vec<(isize, String)> = unsafe {
            let presets: *mut AnyObject =
                msg_send![super(object, AUAudioUnit::class()), userPresets];
            presets.as_ref().map_or_else(Vec::new, |presets| {
                let count: usize = msg_send![presets, count];
                (0..count)
                    .filter_map(|index| {
                        let kept: *mut AnyObject = msg_send![presets, objectAtIndex: index];
                        crate::state::read_preset(kept)
                    })
                    .collect()
            })
        };
        if !crate::quirks::user_preset_has_state(&kept, number, &name) {
            unit.with_host(|host| host.preset = Some((number, name)));
            return;
        }
        let mut error: *mut NSError = std::ptr::null_mut();
        // SAFETY: `-[AUAudioUnit presetStateFor:error:]` (macOS 10.15, iOS 13).
        let state: *mut AnyObject = unsafe {
            msg_send![super(object, AUAudioUnit::class()), presetStateFor: preset, error: &mut error]
        };
        // SAFETY: as in `setFullState:`.
        match unsafe { state.cast::<CFType>().as_ref() } {
            Some(state) => {
                unit.load_user_preset(number, name, state);
            }
            None => log::warn!("auv3: user preset {name:?} has no state"),
        }
    });
}

unsafe extern "C-unwind" fn user_presets(this: *mut AnyObject, _sel: Sel) -> *mut AnyObject {
    // SAFETY: the base class's own list of the presets it keeps: nil or an array of
    // `AUAudioUnitPreset`s, autoreleased.
    let kept: *mut NSArray<AUAudioUnitPreset> =
        unsafe { msg_send![super(&*this, AUAudioUnit::class()), userPresets] };
    unit_method!("userPresets", this, kept.cast(), |unit, _object| {
        // SAFETY: as above, for the call.
        let kept = unsafe { kept.as_ref() };
        Retained::autorelease_return(unit.user_presets(kept)).cast()
    })
}

unsafe extern "C-unwind" fn supports_user_presets(_this: *mut AnyObject, _sel: Sel) -> Bool {
    Bool::YES
}

unsafe extern "C-unwind" fn channel_capabilities(
    this: *mut AnyObject,
    _sel: Sel,
) -> *mut AnyObject {
    unit_method!(
        "channelCapabilities",
        this,
        std::ptr::null_mut(),
        |unit, _object| {
            unit.channel_capabilities()
                .map_or(std::ptr::null_mut(), |pairs| {
                    Retained::autorelease_return(Retained::into_super(Retained::into_super(pairs)))
                        .cast()
                })
        }
    )
}

unsafe extern "C-unwind" fn latency(this: *mut AnyObject, _sel: Sel) -> f64 {
    unit_method!("latency", this, 0.0, |unit, _object| {
        let rate = unit.sample_rate();
        if rate > 0.0 {
            f64::from(unit.engine.latency_frames()) / rate
        } else {
            0.0
        }
    })
}

unsafe extern "C-unwind" fn tail_time(this: *mut AnyObject, _sel: Sel) -> f64 {
    unit_method!("tailTime", this, 0.0, |unit, _object| unit.tail_seconds())
}

unsafe extern "C-unwind" fn should_bypass(this: *mut AnyObject, _sel: Sel) -> Bool {
    unit_method!("shouldBypassEffect", this, Bool::NO, |unit, _object| {
        Bool::new(unit.engine.bypass.load(Ordering::Acquire))
    })
}

unsafe extern "C-unwind" fn set_should_bypass(this: *mut AnyObject, _sel: Sel, bypass: Bool) {
    unit_method!("setShouldBypassEffect", this, (), |unit, _object| unit
        .set_bypass(bypass.as_bool()));
}

unsafe extern "C-unwind" fn can_process_in_place(_this: *mut AnyObject, _sel: Sel) -> Bool {
    // The plugin is handed separate input and output buffers.
    Bool::NO
}

unsafe extern "C-unwind" fn set_rendering_offline(this: *mut AnyObject, _sel: Sel, offline: Bool) {
    // SAFETY: the base class keeps the value its getter answers.
    unsafe {
        let _: () = msg_send![super(&*this, AUAudioUnit::class()), setRenderingOffline: offline];
    }
    unit_method!("setRenderingOffline", this, (), |unit, _object| unit
        .set_offline(offline.as_bool()));
}

unsafe extern "C-unwind" fn supports_mpe(this: *mut AnyObject, _sel: Sel) -> Bool {
    unit_method!("supportsMPE", this, Bool::NO, |unit, _object| Bool::new(
        unit.engine.mpe
    ))
}

unsafe extern "C-unwind" fn midi_protocol(this: *mut AnyObject, _sel: Sel) -> i32 {
    unit_method!(
        "AudioUnitMIDIProtocol",
        this,
        MIDIProtocolID::Protocol_1_0.0,
        |unit, object| unit.engine.caps.midi_protocol(host_midi_protocol(object)).0
    )
}

/// The protocol the host wants the unit's MIDI in (`hostMIDIProtocol`, which the base
/// class keeps; macOS 12 and iOS 15); 0 when it set none.
fn host_midi_protocol(object: &AnyObject) -> MIDIProtocolID {
    // SAFETY: `respondsToSelector:` on our live object, then the base class's property
    // getter, which answers a `MIDIProtocolID` (an `SInt32`).
    unsafe {
        let has: Bool = msg_send![object, respondsToSelector: sel!(hostMIDIProtocol)];
        if !has.as_bool() {
            return MIDIProtocolID(0);
        }
        let protocol: i32 = msg_send![object, hostMIDIProtocol];
        MIDIProtocolID(protocol)
    }
}

unsafe extern "C-unwind" fn midi_output_names(this: *mut AnyObject, _sel: Sel) -> *mut AnyObject {
    unit_method!(
        "MIDIOutputNames",
        this,
        std::ptr::null_mut(),
        |unit, _object| {
            let names: Vec<Retained<NSString>> = unit
                .engine
                .caps
                .midi_output_names()
                .iter()
                .map(|name| NSString::from_str(name))
                .collect();
            Retained::autorelease_return(Retained::into_super(Retained::into_super(
                NSArray::from_retained_slice(&names),
            )))
            .cast()
        }
    )
}

unsafe extern "C-unwind" fn virtual_midi_cable_count(this: *mut AnyObject, _sel: Sel) -> isize {
    unit_method!("virtualMIDICableCount", this, 0, |unit, _object| {
        isize::from(unit.engine.caps.takes_midi())
    })
}

unsafe extern "C-unwind" fn render_context_observer(
    this: *mut AnyObject,
    _sel: Sel,
) -> *mut c_void {
    unit_method!(
        "renderContextObserver",
        this,
        std::ptr::null_mut(),
        |unit, _object| unit
            .render_context_observer
            .as_ref()
            .map_or(std::ptr::null_mut(), |observer| observer
                .as_ptr()
                .cast_mut())
    )
}

unsafe extern "C-unwind" fn provides_user_interface(this: *mut AnyObject, _sel: Sel) -> Bool {
    unit_method!("providesUserInterface", this, Bool::NO, |unit, _object| {
        Bool::new(unit.engine.caps.gui.is_some())
    })
}

unsafe extern "C-unwind" fn set_context_name(this: *mut AnyObject, _sel: Sel, name: *mut NSString) {
    // SAFETY: the base class keeps the name its getter answers.
    unsafe {
        let _: () = msg_send![super(&*this, AUAudioUnit::class()), setContextName: name];
    }
    unit_method!("setContextName", this, (), |unit, _object| {
        // SAFETY: the host's string, or nil.
        let name = unsafe { name.as_ref() }.map(ToString::to_string);
        unit.with_host(|host| host.context_name = name);
        if let Some(track) = unit.engine.caps.track_info.as_ref() {
            track.changed();
        }
    });
}

unsafe extern "C-unwind" fn parameters_for_overview(
    this: *mut AnyObject,
    _sel: Sel,
    count: isize,
) -> *mut AnyObject {
    unit_method!(
        "parametersForOverviewWithCount",
        this,
        std::ptr::null_mut(),
        |unit, _object| {
            let ids: Vec<Retained<NSNumber>> = unit
                .engine
                .overview_params(count.max(0) as usize)
                .into_iter()
                .map(|id| NSNumber::new_u64(u64::from(id)))
                .collect();
            Retained::autorelease_return(Retained::into_super(Retained::into_super(
                NSArray::from_retained_slice(&ids),
            )))
            .cast()
        }
    )
}

unsafe extern "C-unwind" fn should_change_to_format(
    this: *mut AnyObject,
    _sel: Sel,
    format: *mut AnyObject,
    bus: *mut AUAudioUnitBus,
) -> Bool {
    unit_method!("shouldChangeToFormat", this, Bool::NO, |unit, _object| {
        // SAFETY: the host's format and our bus, for the call.
        match unsafe { (format.as_ref(), bus.as_ref()) } {
            (Some(format), Some(bus)) => Bool::new(unit.should_change_format(format, bus)),
            _ => Bool::NO,
        }
    })
}

unsafe extern "C-unwind" fn supported_view_configurations(
    this: *mut AnyObject,
    _sel: Sel,
    configurations: *mut AnyObject,
) -> *mut AnyObject {
    unit_method!(
        "supportedViewConfigurations",
        this,
        std::ptr::null_mut(),
        |unit, _object| {
            // SAFETY: the host's array of `AUAudioUnitViewConfiguration`s, or nil.
            let sizes: Vec<(f64, f64)> =
                unsafe { crate::view::configuration_sizes(configurations) };
            let mutable: Retained<objc2_foundation::NSMutableIndexSet> =
                objc2_foundation::NSMutableIndexSet::new();
            for index in unit.supported_view_configurations(&sizes) {
                mutable.addIndex(index);
            }
            Retained::autorelease_return(Retained::into_super(Retained::into_super(mutable))).cast()
        }
    )
}

unsafe extern "C-unwind" fn select_view_configuration(
    this: *mut AnyObject,
    _sel: Sel,
    configuration: *mut AnyObject,
) {
    unit_method!("selectViewConfiguration", this, (), |unit, _object| {
        // SAFETY: nil or the host's `AUAudioUnitViewConfiguration`, live for the call.
        if let Some(configuration) = unsafe { configuration.as_ref() } {
            // SAFETY: the configuration's two `CGFloat` property getters.
            let (width, height): (f64, f64) = unsafe {
                (
                    msg_send![configuration, width],
                    msg_send![configuration, height],
                )
            };
            unit.select_view_configuration(width, height);
        }
    });
}

impl Unit {
    /// Builds what the `AUAudioUnit` answers from: the parameter tree, the bus arrays and
    /// the render block. `[initialiser]`
    fn attach(self: &Arc<Self>, object: &AnyObject) -> bool {
        // SAFETY: our object is an AUAudioUnit.
        let audio_unit = unsafe { &*(object as *const AnyObject).cast::<AUAudioUnit>() };
        let tree = crate::tree::build(self, &self.engine.table());
        // SAFETY: the unit's own tree, set before any host sees the unit.
        unsafe { audio_unit.setParameterTree(Some(&tree)) };
        let Some(arrays) = crate::buses::make(self, audio_unit) else {
            return false;
        };
        let _ = self
            .bus_arrays
            .set(crate::unit::ObjcPair(arrays.0, arrays.1));
        let unit = Arc::as_ptr(self) as usize;
        let block = RcBlock::new(
            move |flags: *mut u32,
                  time: *const AudioTimeStamp,
                  frames: u32,
                  bus: isize,
                  output: *mut AudioBufferList,
                  events: *const c_void,
                  pull: AURenderPullInputBlock|
                  -> i32 {
                guard_status("auv3 render", || {
                    if flags.is_null() || time.is_null() || output.is_null() {
                        return PARAM_ERR;
                    }
                    // SAFETY: the `AUAudioUnit` owns the unit and this block, and hosts
                    // render only a unit they hold, so the unit outlives the call; the
                    // flags, time stamp, buffer list, events and pull block are the base
                    // class's for this render, checked non-null where they must be.
                    unsafe {
                        let unit = &*(unit as *const Unit);
                        unit.render(
                            &mut *flags,
                            &*time,
                            frames,
                            bus,
                            output,
                            events.cast(),
                            pull,
                        )
                    }
                })
            },
        );
        let _ = self.render_block.set(crate::unit::RenderBlock(block));
        true
    }

    fn bus_array(&self, is_input: bool) -> *mut AnyObject {
        self.bus_arrays.get().map_or(std::ptr::null_mut(), |pair| {
            let array = if is_input { &pair.0 } else { &pair.1 };
            Retained::as_ptr(array).cast_mut().cast()
        })
    }

    fn render_block_ptr(&self) -> BlockPtr<InternalRender> {
        self.render_block
            .get()
            .map_or(std::ptr::null_mut(), |block| RcBlock::as_ptr(&block.0))
    }

    /// Copies the host's blocks and allocates the plugin.
    fn allocate_from(self: &Arc<Self>, object: &AnyObject) -> OSStatus {
        // The host lock for the reads only: `allocate` takes it itself, once, so that it
        // can release it if the plugin has to be activated on the main thread.
        let host = self.enter();
        // SAFETY: `object` is the unit's live `AUAudioUnit`; these are the base class's
        // property getters, read outside the render as Apple asks, and the blocks they
        // return are live (or nil) while the host lock holds off another allocation.
        let (max_frames, blocks) = unsafe {
            let max_frames: u32 = msg_send![object, maximumFramesToRender];
            let musical: objc2_audio_toolbox::AUHostMusicalContextBlock =
                msg_send![object, musicalContextBlock];
            let transport: objc2_audio_toolbox::AUHostTransportStateBlock =
                msg_send![object, transportStateBlock];
            // `MIDIOutputEventListBlock` is macOS 12 and iOS 15.
            let has_list: Bool =
                msg_send![object, respondsToSelector: sel!(MIDIOutputEventListBlock)];
            let list: BlockPtr<MidiEventListOut> = if has_list.as_bool() {
                msg_send![object, MIDIOutputEventListBlock]
            } else {
                std::ptr::null_mut()
            };
            let bytes: BlockPtr<MidiBytesOut> = msg_send![object, MIDIOutputEventBlock];
            (
                max_frames,
                crate::render::HostBlocks::copy(musical, transport, list, bytes),
            )
        };
        // What the plugin is told it may send, and the protocol of its output lists.
        self.engine
            .set_host_midi_protocol(host_midi_protocol(object));
        drop(host);
        self.allocate(max_frames, blocks)
    }

    fn tail_seconds(&self) -> f64 {
        self.engine.tail_seconds(self.sample_rate())
    }

    /// `setShouldBypassEffect:`: the plugin's bypass parameter, or the backend's own
    /// pass-through for a plugin without one.
    fn set_bypass(&self, bypass: bool) {
        let table = self.engine.table();
        match table.bypass.and_then(|id| table.get(id)) {
            Some(param) => {
                let value = if bypass {
                    param.info.max_value
                } else {
                    param.info.min_value
                };
                let tree = self
                    .object()
                    .and_then(|object| object.downcast_ref::<AUAudioUnit>())
                    .and_then(|unit| {
                        // SAFETY: the unit's own live `AUAudioUnit`; a property getter.
                        unsafe { unit.parameterTree() }
                    });
                let node = tree.and_then(|tree| {
                    // SAFETY: the unit's own tree, asked for one of its parameters.
                    unsafe { tree.parameterWithAddress(u64::from(param.id)) }
                });
                match node {
                    // Through the tree, so its observers (the host's own UI) hear it too.
                    // SAFETY: the tree's own parameter; the value observer queues the
                    // value for the plugin.
                    Some(node) => unsafe { node.setValue(value as f32) },
                    None => self.engine.bypass.store(bypass, Ordering::Release),
                }
            }
            None => self.engine.bypass.store(bypass, Ordering::Release),
        }
    }
}

/// `AUAudioUnitFactory`, which the extension's principal class adopts.
pub(crate) fn factory_protocol() -> Option<&'static AnyProtocol> {
    AnyProtocol::get(c"AUAudioUnitFactory")
}
