//! Property dispatch: what `AUBase::DispatchGetPropertyInfo`, `DispatchGetProperty`,
//! `DispatchSetProperty` and `DispatchRemovePropertyValue` answer, with the wrapper
//! builds' additions, for the properties Nova's units answer.

use std::ffi::c_void;
use std::mem::size_of;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use objc2_core_foundation::{CFArray, CFRetained, CFString};

use crate::cf::{cf_string, into_owned_ptr, read_cf_string};
use crate::elements;
use crate::instance::Instance;
use crate::layouts::Layout;
use crate::sys::*;

/// Indexed parameters with more steps than this get no value strings.
const MAX_VALUE_STRINGS: f64 = 1024.0;

mod display;
mod midi_mappings;
mod set;

fn scope_input(scope: u32) -> Option<bool> {
    match scope {
        kAudioUnitScope_Input => Some(true),
        kAudioUnitScope_Output => Some(false),
        _ => None,
    }
}

/// The host's buffer a property is written into: every write is checked against its size.
pub(crate) struct PropertyOut {
    data: *mut c_void,
    capacity: usize,
}

impl PropertyOut {
    /// # Safety
    ///
    /// `data` must hold `capacity` readable and writable bytes for as long as the value
    /// is used.
    pub(crate) unsafe fn new(data: *mut c_void, capacity: usize) -> Self {
        Self { data, capacity }
    }

    /// Writes one value (unaligned); refused when the buffer is smaller than it.
    pub(crate) fn put<T: Copy>(&mut self, value: T) -> Result<(), OSStatus> {
        if size_of::<T>() > self.capacity {
            return Err(kAudioUnitErr_InvalidPropertyValue);
        }
        // SAFETY: the buffer holds `capacity` writable bytes (`new`), at least a `T`;
        // the write is unaligned, as host buffers may be.
        unsafe { self.data.cast::<T>().write_unaligned(value) };
        Ok(())
    }

    /// Reads the value the host put in the buffer, for properties that pass a request in
    /// and its answer out.
    pub(crate) fn request<T: HostData>(&self) -> Result<T, OSStatus> {
        if size_of::<T>() > self.capacity {
            return Err(kAudioUnitErr_InvalidPropertyValue);
        }
        // SAFETY: the buffer holds `capacity` readable bytes (`new`), at least a `T`, and
        // any bytes are a valid `T` (`HostData`); the read is unaligned.
        Ok(unsafe { self.data.cast::<T>().read_unaligned() })
    }

    /// Reads the values the host put in the buffer, as many as it holds, for properties
    /// that pass a list in and its answer out.
    pub(crate) fn request_items<T: HostData>(&self) -> Vec<T> {
        let count = self.capacity / size_of::<T>().max(1);
        (0..count)
            .map(|index| {
                // SAFETY: `index < capacity / size_of::<T>()`, so the item lies inside
                // the buffer's `capacity` readable bytes (`new`), and any bytes are a
                // valid `T` (`HostData`); the read is unaligned.
                unsafe { self.data.cast::<T>().add(index).read_unaligned() }
            })
            .collect()
    }

    /// Writes as many of `items` as the buffer holds (unaligned), and returns the bytes
    /// written. A list read again after `GetPropertyInfo` may have grown since (a learn
    /// adds a mapping, a rescan a parameter): the buffer bounds the write, never the list.
    /// Refused when the list has entries and not one fits.
    pub(crate) fn put_items<T: Copy>(&mut self, items: &[T]) -> Result<u32, OSStatus> {
        let fits = self.capacity / size_of::<T>().max(1);
        if fits == 0 && !items.is_empty() {
            return Err(kAudioUnitErr_InvalidPropertyValue);
        }
        for (index, item) in items.iter().take(fits).enumerate() {
            // SAFETY: `index < capacity / size_of::<T>()`, so the item lies inside the
            // buffer's `capacity` writable bytes (`new`).
            unsafe { self.data.cast::<T>().add(index).write_unaligned(*item) };
        }
        Ok((items.len().min(fits) * size_of::<T>()) as u32)
    }

    /// Writes one variable-size value whole, and returns its size; refused when it
    /// doesn't fit.
    pub(crate) fn put_bytes(&mut self, bytes: &[u8]) -> Result<u32, OSStatus> {
        if bytes.len() > self.capacity {
            return Err(kAudioUnitErr_InvalidPropertyValue);
        }
        // SAFETY: `bytes.len() <= capacity`, the buffer's writable size (`new`), and a
        // borrowed slice can't overlap a buffer the host owns exclusively for the call.
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), self.data.cast::<u8>(), bytes.len())
        };
        Ok(bytes.len() as u32)
    }
}

/// Plain data a host hands over as bytes: any bit pattern is a valid value.
///
/// # Safety
///
/// Implementors must be `repr(C)` structs or primitives of integers, floats, raw pointers
/// and optional function pointers only (no references, `NonNull`, enums or `bool`).
pub(crate) unsafe trait HostData: Copy {}

// SAFETY: integers, floats and raw pointers take any bits.
unsafe impl HostData for u32 {}
// SAFETY: as above.
unsafe impl HostData for i32 {}
// SAFETY: as above.
unsafe impl HostData for f64 {}
// SAFETY: as above.
unsafe impl<T> HostData for *const T {}
// SAFETY: two integers and a raw pointer.
unsafe impl HostData for AudioUnitParameterNameInfo {}
// SAFETY: an integer and two raw pointers.
unsafe impl HostData for StringFromValueRequest {}
// SAFETY: an integer, a raw pointer and a float.
unsafe impl HostData for ValueFromStringRequest {}
// SAFETY: a raw pointer and an integer.
unsafe impl HostData for HostIdentifier {}
// SAFETY: a raw pointer and two integers.
unsafe impl HostData for AudioUnitConnection {}
// SAFETY: an optional function pointer (null is `None`) and a raw pointer.
unsafe impl HostData for RenderCallbackStruct {}
// SAFETY: an integer and a raw pointer.
unsafe impl HostData for AUPreset {}
// SAFETY: an optional function pointer (null is `None`) and a raw pointer.
unsafe impl HostData for AUMIDIOutputCallbackStruct {}
// SAFETY: two floats.
unsafe impl HostData for AudioUnitFrequencyResponseBin {}

/// Reads a property value the host passed to `SetProperty`.
///
/// # Safety
///
/// `data` must hold `size_of::<T>()` readable bytes.
unsafe fn read<T: HostData>(data: *const c_void) -> T {
    // SAFETY: readable for a `T` (guaranteed by the caller), and any bytes are a valid
    // `T` (`HostData`); the read is unaligned.
    unsafe { data.cast::<T>().read_unaligned() }
}

impl Instance {
    /// Whether `element` of `scope` exists (`AUBase::GetElement`).
    fn check_element(&self, scope: u32, element: u32) -> Result<(), OSStatus> {
        let count = self.element_count(scope)?;
        if element < count {
            Ok(())
        } else {
            Err(kAudioUnitErr_InvalidElement)
        }
    }

    fn element_count(&self, scope: u32) -> Result<u32, OSStatus> {
        match scope {
            kAudioUnitScope_Global => Ok(1),
            kAudioUnitScope_Input => Ok(self.with_host(|host| host.buses.inputs.len() as u32)),
            kAudioUnitScope_Output => Ok(self.with_host(|host| host.buses.outputs.len() as u32)),
            kAudioUnitScope_Group | kAudioUnitScope_Part => Ok(0),
            _ => Err(kAudioUnitErr_InvalidScope),
        }
    }

    /// An I/O element's stream format; the global scope's is output 0's.
    fn stream_format(
        &self,
        scope: u32,
        element: u32,
    ) -> Result<AudioStreamBasicDescription, OSStatus> {
        self.with_host(|host| {
            let element = match scope {
                kAudioUnitScope_Input => host.buses.inputs.get(element as usize),
                kAudioUnitScope_Output => host.buses.outputs.get(element as usize),
                kAudioUnitScope_Global => host.buses.outputs.first(),
                _ => return Err(kAudioUnitErr_InvalidScope),
            };
            element
                .map(|element| element.format)
                .ok_or(kAudioUnitErr_InvalidElement)
        })
    }

    /// Whether an element's stream format can be set now: not while the unit is
    /// initialized (the plugin is active at the formats it has), and not on a connected
    /// input, whose format is its source's.
    fn format_writable(&self, scope: u32, element: u32) -> bool {
        self.with_host(|host| {
            !host.initialized
                && match scope {
                    kAudioUnitScope_Input => host
                        .buses
                        .inputs
                        .get(element as usize)
                        .is_some_and(|input| !input.connected),
                    kAudioUnitScope_Output | kAudioUnitScope_Global => true,
                    _ => false,
                }
        })
    }

    fn supports_cocoa_ui(&self) -> bool {
        self.engine.caps.gui.as_ref().is_some_and(|gui| {
            gui.api_support()
                .is_api_supported(nova_plugin_api::GuiApi::Cocoa, false)
        })
    }

    /// The layout an I/O element reports: the tag of its effective layout when it has a
    /// port, else what the host set. 0 bytes for none.
    fn channel_layout(&self, scope: u32, element: u32) -> Result<Vec<u8>, OSStatus> {
        let Some(is_input) = scope_input(scope) else {
            return Err(kAudioUnitErr_InvalidScope);
        };
        self.check_element(scope, element)?;
        Ok(self.with_host(|host| {
            let tag = host.buses.effective_tag(is_input, element as usize);
            if tag != 0 {
                return Layout::of_tag(tag).bytes();
            }
            host.buses.list(is_input)[element as usize]
                .layout
                .as_ref()
                .map(Layout::bytes)
                .unwrap_or_default()
        }))
    }

    fn channel_layout_tags(
        &self,
        scope: u32,
        element: u32,
    ) -> Result<Vec<AudioChannelLayoutTag>, OSStatus> {
        let Some(is_input) = scope_input(scope) else {
            return Err(kAudioUnitErr_InvalidScope);
        };
        self.check_element(scope, element)?;
        Ok(self.with_host(|host| host.buses.tags(is_input, element as usize)))
    }

    /// The range of an indexed parameter that has value strings.
    fn value_string_range(&self, scope: u32, id: u32) -> Result<(f64, f64), OSStatus> {
        if scope != kAudioUnitScope_Global {
            return Err(kAudioUnitErr_InvalidProperty);
        }
        let table = self.engine.table();
        let param = table.get(id).ok_or(kAudioUnitErr_InvalidProperty)?;
        let (min, max) = (param.info.min_value, param.info.max_value);
        let has_text = param
            .flags
            .contains(AudioUnitParameterOptions::Flag_ValuesHaveStrings);
        if !param.is_indexed() || !has_text || max < min || max - min > MAX_VALUE_STRINGS {
            return Err(kAudioUnitErr_InvalidProperty);
        }
        Ok((min, max))
    }

    /// `ParameterValueStrings`: the name of each step of an indexed parameter.
    fn value_strings(
        &self,
        scope: u32,
        id: u32,
    ) -> Result<CFRetained<CFArray<CFString>>, OSStatus> {
        let (min, max) = self.value_string_range(scope, id)?;
        let mut strings = Vec::new();
        let mut value = min;
        while value <= max {
            let text = self
                .engine
                .caps
                .params
                .value_to_text(id, value)
                .map_err(|_| kAudioUnitErr_InvalidProperty)?;
            strings.push(cf_string(&text));
            value += 1.0;
        }
        Ok(CFArray::from_retained_objects(&strings))
    }

    // GetPropertyInfo.

    /// `AudioUnitGetPropertyInfo`: the property's size and whether it's writable.
    pub(crate) fn property_info(
        &self,
        id: u32,
        scope: u32,
        element: u32,
    ) -> Result<(u32, bool), OSStatus> {
        let global = |result: (u32, bool)| {
            if scope == kAudioUnitScope_Global {
                Ok(result)
            } else {
                Err(kAudioUnitErr_InvalidScope)
            }
        };
        let ptr = size_of::<*const c_void>() as u32;
        let validated = |result: (u32, bool)| -> Result<(u32, bool), OSStatus> {
            self.check_element(scope, element)?;
            Ok(result)
        };
        match id {
            kAudioUnitProperty_MakeConnection | kAudioUnitProperty_SetRenderCallback => {
                if scope != kAudioUnitScope_Input && scope != kAudioUnitScope_Global {
                    return Err(kAudioUnitErr_InvalidScope);
                }
                let size = if id == kAudioUnitProperty_MakeConnection {
                    size_of::<AudioUnitConnection>()
                } else {
                    size_of::<RenderCallbackStruct>()
                };
                validated((size as u32, true))
            }
            kAudioUnitProperty_StreamFormat => validated((
                size_of::<AudioStreamBasicDescription>() as u32,
                self.format_writable(scope, element),
            )),
            kAudioUnitProperty_SampleRate => validated((8, self.format_writable(scope, element))),
            kAudioUnitProperty_ClassInfo => global((ptr, true)),
            kAudioUnitProperty_FactoryPresets => {
                if scope != kAudioUnitScope_Global {
                    return Err(kAudioUnitErr_InvalidScope);
                }
                if !self.engine.has_factory_presets() {
                    return Err(kAudioUnitErr_InvalidProperty);
                }
                Ok((ptr, false))
            }
            kAudioUnitProperty_PresentPreset => global((size_of::<AUPreset>() as u32, true)),
            kAudioUnitProperty_ElementName => validated((ptr, true)),
            kAudioUnitProperty_ParameterList => {
                let count = if scope == kAudioUnitScope_Global {
                    self.engine.table().len() as u32
                } else {
                    self.element_count(scope)?;
                    0
                };
                Ok((4 * count, false))
            }
            kAudioUnitProperty_ParameterInfo => {
                Ok((size_of::<AudioUnitParameterInfo>() as u32, false))
            }
            kAudioUnitProperty_ParameterHistoryInfo => Ok((8, false)),
            kAudioUnitProperty_ElementCount => {
                let writable = scope_input(scope).is_some_and(|is_input| {
                    elements::Buses::bus_count_writable(&self.engine.sources, is_input)
                });
                Ok((4, writable))
            }
            kAudioUnitProperty_Latency | kAudioUnitProperty_TailTime => {
                validated(global((8, false))?)
            }
            kAudioUnitProperty_MaximumFramesPerSlice => validated(global((4, true))?),
            kAudioUnitProperty_LastRenderError => validated(global((4, false))?),
            kAudioUnitProperty_SupportedNumChannels => {
                if scope != kAudioUnitScope_Global {
                    return Err(kAudioUnitErr_InvalidScope);
                }
                let count = self.with_host(|host| host.buses.channel_info().len() as u32);
                if count == 0 {
                    return Err(kAudioUnitErr_InvalidProperty);
                }
                validated((count * size_of::<AUChannelInfo>() as u32, false))
            }
            kAudioUnitProperty_SupportedChannelLayoutTags => {
                let tags = self.channel_layout_tags(scope, element)?;
                if tags.is_empty() {
                    return Err(kAudioUnitErr_InvalidProperty);
                }
                Ok((4 * tags.len() as u32, false))
            }
            kAudioUnitProperty_AudioChannelLayout => {
                let layout = self.channel_layout(scope, element)?;
                if layout.is_empty() {
                    let tags = self.channel_layout_tags(scope, element)?;
                    return Err(if tags.is_empty() {
                        kAudioUnitErr_InvalidProperty
                    } else {
                        kAudioUnitErr_InvalidPropertyValue
                    });
                }
                Ok((layout.len() as u32, true))
            }
            kAudioUnitProperty_ShouldAllocateBuffer => {
                if scope_input(scope).is_none() {
                    return Err(kAudioUnitErr_InvalidScope);
                }
                validated((4, true))
            }
            kAudioUnitProperty_ParameterValueStrings => {
                self.value_string_range(scope, element)?;
                Ok((ptr, false))
            }
            kAudioUnitProperty_HostCallbacks => {
                validated(global((size_of::<HostCallbackInfo>() as u32, true))?)
            }
            kAudioUnitProperty_ContextName | kAudioUnitProperty_NickName => {
                validated(global((ptr, true))?)
            }
            // No icon: the scope is still checked first, as `AUBase` checks it.
            kAudioUnitProperty_IconLocation if scope != kAudioUnitScope_Global => {
                Err(kAudioUnitErr_InvalidScope)
            }
            kAudioUnitProperty_IconLocation => Err(kAudioUnitErr_InvalidProperty),
            kAudioUnitProperty_ParameterClumpName | kAudioUnitProperty_ParameterIDName => {
                validated((size_of::<AudioUnitParameterNameInfo>() as u32, false))
            }
            kAudioUnitProperty_LastRenderSampleTime => validated(global((8, false))?),
            kAudioUnitProperty_FrequencyResponse => self.frequency_response_info(scope, element),
            _ if scope != kAudioUnitScope_Global => Err(kAudioUnitErr_InvalidProperty),
            kAudioUnitProperty_ParametersForOverview => self.overview_info(),
            kAudioUnitProperty_SupportsMPE => Ok((4, false)),
            kAudioUnitProperty_AUHostIdentifier => {
                Ok((size_of::<AUHostVersionIdentifier>() as u32, true))
            }
            kAudioUnitProperty_ParameterStringFromValue => {
                Ok((size_of::<AudioUnitParameterStringFromValue>() as u32, true))
            }
            kAudioUnitProperty_ParameterValueFromString => {
                Ok((size_of::<AudioUnitParameterValueFromString>() as u32, true))
            }
            kMusicDeviceProperty_InstrumentCount => Ok((4, false)),
            kAudioUnitProperty_RenderContextObserver => {
                if self.render_context_observer.is_none() {
                    return Err(kAudioUnitErr_InvalidProperty);
                }
                Ok((size_of::<*const c_void>() as u32, false))
            }
            kAudioUnitProperty_AllParameterMIDIMappings
            | kAudioUnitProperty_AddParameterMIDIMapping
            | kAudioUnitProperty_RemoveParameterMIDIMapping
            | kAudioUnitProperty_HotMapParameterMIDIMapping => self
                .midi_mapping_info(id)
                .ok_or(kAudioUnitErr_InvalidProperty),
            kMusicDeviceProperty_MIDIXMLNames => {
                if self.engine.caps.note_name.is_none() {
                    return Err(kAudioUnitErr_InvalidProperty);
                }
                Ok((size_of::<*const c_void>() as u32, false))
            }
            // Only for a plugin with a bypass parameter: without one the host bypasses the
            // insert its own way instead of showing an effect bypassed that still processes.
            kAudioUnitProperty_BypassEffect => {
                if self.engine.table().bypass.is_none() {
                    return Err(kAudioUnitErr_InvalidProperty);
                }
                Ok((4, true))
            }
            kAudioUnitProperty_OfflineRender | kMusicDeviceProperty_SupportsStartStopNote => {
                Ok((4, true))
            }
            kAudioUnitProperty_CocoaUI => {
                if !self.supports_cocoa_ui() {
                    return Err(kAudioUnitErr_InvalidProperty);
                }
                Ok((size_of::<AudioUnitCocoaViewInfo>() as u32, false))
            }
            kAudioUnitProperty_MIDIOutputCallbackInfo => Ok((ptr, false)),
            kAudioUnitProperty_MIDIOutputCallback => {
                Ok((size_of::<AUMIDIOutputCallbackStruct>() as u32, true))
            }
            kAudioUnitProperty_AudioUnitMIDIProtocol => Ok((4, false)),
            kAudioUnitProperty_MIDIOutputEventListCallback => Ok((ptr, true)),
            kAudioUnitProperty_HostMIDIProtocol => Ok((4, true)),
            crate::sys::PROPERTY_VIEW_CONNECTION => Ok((ptr, false)),
            _ => Err(kAudioUnitErr_InvalidProperty),
        }
    }

    // GetProperty.

    /// `AudioUnitGetProperty`, with `AUBase`'s size handling: a null buffer asks for the
    /// size, a short one gets the property truncated.
    ///
    /// # Safety
    ///
    /// `size` must be null or the host's live in/out size, and `out` null or a buffer of
    /// the `*size` bytes it states, readable and writable for the call.
    pub(crate) unsafe fn get_property(
        self: &Arc<Self>,
        id: u32,
        scope: u32,
        element: u32,
        out: *mut c_void,
        size: *mut u32,
    ) -> OSStatus {
        if size.is_null() {
            return PARAM_ERR;
        }
        let actual = match self.property_info(id, scope, element) {
            Ok((actual, _)) => actual,
            Err(status) => {
                if out.is_null() {
                    // SAFETY: `size` is the host's in/out size (the caller's guarantee),
                    // checked non-null above.
                    unsafe { *size = 0 };
                }
                return status;
            }
        };
        if out.is_null() {
            // SAFETY: as above, the host's size.
            unsafe { *size = actual };
            return NO_ERR;
        }
        // SAFETY: as above, the host's size.
        let given = unsafe { *size };
        if given == 0 {
            return PARAM_ERR;
        }
        let result = if given < actual {
            // A buffer of the full size, starting with what the host put in (properties
            // that pass values in read them), copied back as far as the host's goes.
            let mut temporary = vec![0u8; actual as usize];
            // SAFETY: the host's buffer holds the `given` bytes it stated, and
            // `temporary` the larger `actual`; they are separate allocations.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    out.cast::<u8>(),
                    temporary.as_mut_ptr(),
                    given as usize,
                )
            };
            let mut written = None;
            // SAFETY: `temporary` is `actual` bytes, alive until after the call.
            let mut staged =
                unsafe { PropertyOut::new(temporary.as_mut_ptr().cast(), actual as usize) };
            let result = self
                .property_data(id, scope, element, &mut staged, &mut written)
                .err()
                .unwrap_or(NO_ERR);
            if result == NO_ERR {
                let copied = written.unwrap_or(actual).min(given);
                // SAFETY: `copied` is at most `given` (the host's buffer) and at most
                // `actual` (`temporary`); `size` is the host's, as above.
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        temporary.as_ptr(),
                        out.cast::<u8>(),
                        copied as usize,
                    );
                    *size = copied;
                };
            }
            result
        } else {
            let mut written = None;
            // SAFETY: the host's buffer of the `given` bytes it stated (the caller's
            // guarantee), for the call.
            let mut out = unsafe { PropertyOut::new(out, given as usize) };
            let result = self
                .property_data(id, scope, element, &mut out, &mut written)
                .err()
                .unwrap_or(NO_ERR);
            if result == NO_ERR {
                // SAFETY: the host's size, as above.
                unsafe { *size = written.unwrap_or(actual) };
            }
            result
        };
        if result != NO_ERR {
            // SAFETY: the host's size, as above.
            unsafe { *size = 0 };
        }
        result
    }

    /// Writes a property into `out`. Lists and layouts are read again here and may have
    /// changed since `property_info` sized them: the buffer bounds what is written, and
    /// `written` says how many bytes they took.
    fn property_data(
        self: &Arc<Self>,
        id: u32,
        scope: u32,
        element: u32,
        out: &mut PropertyOut,
        written: &mut Option<u32>,
    ) -> Result<(), OSStatus> {
        match id {
            kAudioUnitProperty_StreamFormat => out.put(self.stream_format(scope, element)?)?,
            kAudioUnitProperty_SampleRate => {
                out.put(self.stream_format(scope, element)?.mSampleRate)?
            }
            kAudioUnitProperty_ParameterList => {
                let ids: Vec<u32> = if scope == kAudioUnitScope_Global {
                    self.engine.table().iter().map(|param| param.id).collect()
                } else {
                    Vec::new()
                };
                *written = Some(out.put_items(&ids)?);
            }
            kAudioUnitProperty_ParameterInfo => {
                if scope != kAudioUnitScope_Global {
                    return Err(kAudioUnitErr_InvalidParameter);
                }
                let table = self.engine.table();
                let param = table.get(element).ok_or(kAudioUnitErr_InvalidParameter)?;
                let (name, cf_name) = crate::quirks::parameter_name_fields(param);
                // A +1 reference, as the name's: the flags say the host releases both.
                let unit_name = param
                    .unit_name()
                    .map_or(std::ptr::null(), |text| into_owned_ptr(cf_string(text)));
                out.put(AudioUnitParameterInfo {
                    name,
                    unitName: unit_name,
                    clumpID: param.clump,
                    cfNameString: cf_name,
                    unit: param.unit,
                    minValue: param.info.min_value as f32,
                    maxValue: param.info.max_value as f32,
                    defaultValue: param.info.default_value as f32,
                    flags: param.flags,
                })?;
            }
            kAudioUnitProperty_ClassInfo => {
                out.put(into_owned_ptr(self.save_state()?).cast::<c_void>())?
            }
            kAudioUnitProperty_FactoryPresets => {
                out.put(into_owned_ptr(self.factory_presets()?).cast::<c_void>())?
            }
            kAudioUnitProperty_PresentPreset => {
                let (number, name) =
                    self.with_host(|host| (host.preset_number, host.preset_name.clone()));
                out.put(AUPreset {
                    presetNumber: number,
                    presetName: into_owned_ptr(name),
                })?;
            }
            kAudioUnitProperty_ElementName => {
                let name = self.with_host(|host| {
                    scope_input(scope)
                        .and_then(|is_input| host.buses.list(is_input).get(element as usize))
                        .and_then(|element| element.name.clone())
                });
                out.put(into_owned_ptr(name.ok_or(kAudioUnitErr_PropertyNotInUse)?))?;
            }
            kAudioUnitProperty_ElementCount => out.put(self.element_count(scope)?)?,
            kAudioUnitProperty_Latency => {
                let rate = self.sample_rate();
                let latency = if rate > 0.0 {
                    f64::from(self.engine.latency_frames()) / rate
                } else {
                    0.0
                };
                out.put(latency)?;
            }
            kAudioUnitProperty_TailTime => out.put(self.engine.tail_seconds(self.sample_rate()))?,
            kAudioUnitProperty_MaximumFramesPerSlice => {
                out.put(self.with_host(|host| host.max_frames))?
            }
            kAudioUnitProperty_LastRenderError => {
                out.put(self.last_render_error.swap(0, Ordering::AcqRel))?
            }
            kAudioUnitProperty_SupportedNumChannels => {
                let info = self.with_host(|host| host.buses.channel_info().to_vec());
                *written = Some(out.put_items(&info)?);
            }
            kAudioUnitProperty_SupportedChannelLayoutTags => {
                let tags = self.channel_layout_tags(scope, element)?;
                *written = Some(out.put_items(&tags)?);
            }
            kAudioUnitProperty_AudioChannelLayout => {
                // A layout is one variable-size struct: whole or not at all.
                let bytes = self.channel_layout(scope, element)?;
                if bytes.is_empty() {
                    return Err(kAudioUnitErr_InvalidProperty);
                }
                *written = Some(out.put_bytes(&bytes)?);
            }
            kAudioUnitProperty_ShouldAllocateBuffer => {
                let allocate = self.with_host(|host| {
                    scope_input(scope)
                        .and_then(|is_input| host.buses.list(is_input).get(element as usize))
                        .is_some_and(|element| element.allocate)
                });
                out.put(u32::from(allocate))?;
            }
            kAudioUnitProperty_ParameterValueStrings => {
                out.put(into_owned_ptr(self.value_strings(scope, element)?).cast::<c_void>())?
            }
            kAudioUnitProperty_HostCallbacks => {
                let callbacks = self.render_config.get().host_callbacks;
                out.put(callbacks)?;
            }
            kAudioUnitProperty_ContextName => {
                match self.with_host(|host| host.context_name.clone()) {
                    Some(name) => out.put(into_owned_ptr(name))?,
                    None => {
                        out.put(std::ptr::null::<CFString>())?;
                        return Err(kAudioUnitErr_PropertyNotInUse);
                    }
                }
            }
            kAudioUnitProperty_NickName => {
                let name = self.with_host(|host| host.nick_name.clone());
                out.put(name.map_or(std::ptr::null(), into_owned_ptr))?;
            }
            kAudioUnitProperty_ParameterClumpName => {
                let mut info: AudioUnitParameterNameInfo = out.request()?;
                if info.inID == kAudioUnitClumpID_System {
                    return Err(kAudioUnitErr_InvalidPropertyValue);
                }
                if scope != kAudioUnitScope_Global {
                    return Err(kAudioUnitErr_InvalidProperty);
                }
                let name = self
                    .engine
                    .clumps
                    .name(info.inID)
                    .ok_or(kAudioUnitErr_InvalidProperty)?;
                // A desired length of 0 (or the "full" -1) is the whole name.
                let name = match usize::try_from(info.inDesiredLength) {
                    Ok(length) if length > 0 => nova_format_runtime::utf8_prefix(&name, length),
                    _ => &name,
                };
                info.outName = into_owned_ptr(cf_string(name));
                out.put(info)?;
            }
            kAudioUnitProperty_ParameterIDName => {
                let mut info: AudioUnitParameterNameInfo = out.request()?;
                if scope != kAudioUnitScope_Global {
                    return Err(kAudioUnitErr_InvalidProperty);
                }
                let table = self.engine.table();
                let param = table.get(info.inID).ok_or(kAudioUnitErr_InvalidParameter)?;
                // The plugin's short name when the host wants fewer characters, else the
                // name cut to that many.
                let name = match usize::try_from(info.inDesiredLength) {
                    Ok(length) if length > 0 => self
                        .engine
                        .caps
                        .params
                        .short_name(info.inID, length)
                        .unwrap_or_else(|| param.info.name.chars().take(length).collect()),
                    _ => param.info.name.clone(),
                };
                info.outName = into_owned_ptr(cf_string(&name));
                out.put(info)?;
            }
            kAudioUnitProperty_LastRenderSampleTime => out.put(self.last_render_time())?,
            kAudioUnitProperty_FrequencyResponse => *written = Some(self.frequency_response(out)?),
            kAudioUnitProperty_ParametersForOverview => *written = Some(self.overview(out)?),
            kAudioUnitProperty_AllParameterMIDIMappings
            | kAudioUnitProperty_HotMapParameterMIDIMapping => {
                *written = Some(self.get_midi_mappings(id, out)?);
            }
            kAudioUnitProperty_RenderContextObserver => {
                let observer = self
                    .render_context_observer
                    .as_ref()
                    .ok_or(kAudioUnitErr_InvalidProperty)?;
                out.put(observer.retained_ptr())?;
            }
            kMusicDeviceProperty_MIDIXMLNames => {
                let names = self
                    .engine
                    .caps
                    .note_name
                    .as_ref()
                    .ok_or(kAudioUnitErr_InvalidProperty)?;
                let url = crate::midnam::write(
                    self.plugin_id,
                    names.names(),
                    self.plugin_vendor,
                    self.plugin_name,
                )
                .ok_or(kAudioUnitErr_InvalidPropertyValue)?;
                // The host releases the URL.
                out.put(into_owned_ptr(url))?;
            }
            kAudioUnitProperty_SupportsMPE => out.put(u32::from(self.engine.mpe))?,
            kAudioUnitProperty_ParameterStringFromValue => {
                let mut request: StringFromValueRequest = out.request()?;
                let table = self.engine.table();
                // SAFETY: `value` is null (meaning the current value) or the host's
                // float, live for the call.
                let value = match unsafe { request.value.as_ref() } {
                    Some(value) => Some(*value),
                    None => table.get(request.param).map(|param| param.value()),
                };
                let value = value.ok_or(kAudioUnitErr_InvalidProperty)?;
                let text = self
                    .engine
                    .caps
                    .params
                    .value_to_text(request.param, f64::from(value))
                    .map_err(|_| kAudioUnitErr_InvalidProperty)?;
                request.string = into_owned_ptr(cf_string(&text));
                out.put(request)?;
            }
            kAudioUnitProperty_ParameterValueFromString => {
                let mut request: ValueFromStringRequest = out.request()?;
                // SAFETY: null or the host's string, live for the call.
                let text = unsafe { read_cf_string(request.string) }.unwrap_or_default();
                let value = self
                    .engine
                    .caps
                    .params
                    .text_to_value(request.param, &text)
                    .map_err(|_| kAudioUnitErr_InvalidPropertyValue)?;
                request.value = value as f32;
                out.put(request)?;
            }
            kMusicDeviceProperty_InstrumentCount => {
                // A mono-timbral instrument answers 0 instruments.
                out.put(0u32)?;
                if self.description.componentType != kAudioUnitType_MusicDevice {
                    return Err(kAudioUnitErr_InvalidProperty);
                }
            }
            kAudioUnitProperty_BypassEffect => {
                out.put(u32::from(self.engine.bypass.load(Ordering::Acquire)))?
            }
            kAudioUnitProperty_OfflineRender => {
                out.put(u32::from(self.with_host(|host| host.offline)))?
            }
            kMusicDeviceProperty_SupportsStartStopNote => out.put(1u32)?,
            kAudioUnitProperty_CocoaUI => {
                out.put(crate::view::cocoa_view_info(self).ok_or(kAudioUnitErr_InvalidProperty)?)?
            }
            kAudioUnitProperty_MIDIOutputCallbackInfo => {
                let names: Vec<CFRetained<CFString>> = self
                    .engine
                    .caps
                    .midi_output_names()
                    .iter()
                    .map(|name| cf_string(name))
                    .collect();
                if names.is_empty() {
                    return Err(kAudioUnitErr_InvalidProperty);
                }
                out.put(into_owned_ptr(CFArray::from_retained_objects(&names)).cast::<c_void>())?;
            }
            kAudioUnitProperty_AudioUnitMIDIProtocol => out.put(self.engine.midi_protocol().0)?,
            crate::sys::PROPERTY_VIEW_CONNECTION => out.put(Arc::as_ptr(self).cast::<c_void>())?,
            _ => return Err(kAudioUnitErr_InvalidProperty),
        }
        Ok(())
    }
}

#[cfg(test)]
mod property_out_tests {
    use super::*;

    /// A writer over the first `capacity` bytes of `buffer`.
    fn out_over<T>(buffer: &mut [T], capacity: usize) -> PropertyOut {
        assert!(capacity <= size_of_val(buffer));
        // SAFETY: within `buffer`, which outlives the writer in each test.
        unsafe { PropertyOut::new(buffer.as_mut_ptr().cast(), capacity) }
    }

    #[test]
    fn a_list_that_grew_since_its_size_was_asked_stops_at_the_buffer() {
        // Room for two entries, and a list of three (one added after GetPropertyInfo).
        let mut buffer = [0u32; 3];
        let canary = 0xdead_beef;
        buffer[2] = canary;
        let written = out_over(&mut buffer, 8).put_items(&[1u32, 2, 3]);
        assert_eq!(written, Ok(8));
        assert_eq!(buffer, [1, 2, canary]);
    }

    #[test]
    fn a_buffer_too_small_for_one_entry_is_refused_and_untouched() {
        let mut buffer = [0u8; 4];
        let written = out_over(&mut buffer, 4).put_items(&[7u64]);
        assert_eq!(written, Err(kAudioUnitErr_InvalidPropertyValue));
        assert_eq!(buffer, [0; 4]);
        // An empty list fits anywhere.
        assert_eq!(out_over(&mut buffer, 4).put_items::<u64>(&[]), Ok(0));
    }

    #[test]
    fn entries_go_into_an_unaligned_buffer() {
        let mut buffer = [0u8; 17];
        // One byte in: no 8-byte alignment.
        let written = out_over(&mut buffer[1..], 16).put_items(&[0x0102_0304_0506_0708_u64, 9]);
        assert_eq!(written, Ok(16));
        assert_eq!(
            u64::from_ne_bytes(buffer[1..9].try_into().unwrap()),
            0x0102_0304_0506_0708
        );
        assert_eq!(buffer[0], 0);
    }

    #[test]
    fn a_value_larger_than_the_buffer_is_refused_and_nothing_is_written() {
        let mut buffer = [0u8; 8];
        let mut out = out_over(&mut buffer, 4);
        assert_eq!(out.put(1u64), Err(kAudioUnitErr_InvalidPropertyValue));
        assert_eq!(
            out.request::<f64>(),
            Err(kAudioUnitErr_InvalidPropertyValue)
        );
        assert_eq!(
            out.put_bytes(&[1; 5]),
            Err(kAudioUnitErr_InvalidPropertyValue)
        );
        assert_eq!(out.put(0x0403_0201_u32), Ok(()));
        assert_eq!(buffer, [1, 2, 3, 4, 0, 0, 0, 0]);
    }
}
