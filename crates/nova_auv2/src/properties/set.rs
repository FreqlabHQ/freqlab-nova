//! `AudioUnitSetProperty` (and its null-data form, which removes a value), the helpers it
//! needs, and the listener and render-notification lists.

use std::ffi::c_void;
use std::mem::size_of;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use nova_au_common::engine::MAX_FRAMES_LIMIT;
use objc2_core_foundation::CFString;

use super::{read, scope_input};
use crate::cf::{read_cf_string, retain};
use crate::elements::{self, is_float, is_sane, same_format};
use crate::instance::{Instance, Listener};
use crate::layouts::{self, Layout, tag_channels};
use crate::render::InputSource;
use crate::render_config::Notify;
use crate::sys::*;

impl Instance {
    /// `AudioUnitSetProperty`: null data with size 0 removes a value.
    ///
    /// # Safety
    ///
    /// `data` must be null or hold `size` readable bytes that are a value of the
    /// property `id` (pointers in it null or live for the call).
    pub(crate) unsafe fn set_property(
        self: &Arc<Self>,
        id: u32,
        scope: u32,
        element: u32,
        data: *const c_void,
        size: u32,
    ) -> OSStatus {
        if data.is_null() && size == 0 {
            return self.remove_property(id, scope, element);
        }
        if data.is_null() || size == 0 {
            return PARAM_ERR;
        }
        let size = size as usize;
        let ptr = size_of::<*const c_void>();
        match id {
            kAudioUnitProperty_MakeConnection => {
                if size < size_of::<AudioUnitConnection>() {
                    return kAudioUnitErr_InvalidPropertyValue;
                }
                // SAFETY: `data` holds `size` bytes (the caller's guarantee), checked to
                // be at least the value read. The same holds for every `read` below,
                // each after its own size check.
                self.set_connection(unsafe { read(data) })
            }
            kAudioUnitProperty_SetRenderCallback => {
                if size < size_of::<RenderCallbackStruct>() {
                    return kAudioUnitErr_InvalidPropertyValue;
                }
                // An input element's source: the scopes `GetPropertyInfo` answers for.
                if scope != kAudioUnitScope_Input && scope != kAudioUnitScope_Global {
                    return kAudioUnitErr_InvalidScope;
                }
                // SAFETY: as above.
                let callback: RenderCallbackStruct = unsafe { read(data) };
                let source = match callback.render {
                    Some(render) => InputSource::Callback {
                        render,
                        context: callback.context,
                    },
                    None => InputSource::None,
                };
                if let Err(status) = self.set_source(element, source) {
                    return status;
                }
                self.property_changed(id, kAudioUnitScope_Input, element);
                NO_ERR
            }
            kAudioUnitProperty_ElementCount => {
                if size != 4 {
                    return kAudioUnitErr_InvalidPropertyValue;
                }
                let Some(is_input) = scope_input(scope) else {
                    return kAudioUnitErr_PropertyNotWritable;
                };
                if !elements::Buses::bus_count_writable(&self.engine.sources, is_input) {
                    return kAudioUnitErr_PropertyNotWritable;
                }
                // SAFETY: as above.
                let result = self.set_bus_count(scope, unsafe { read(data) });
                if result == NO_ERR {
                    self.property_changed(id, scope, element);
                }
                result
            }
            kAudioUnitProperty_MaximumFramesPerSlice => {
                if size != 4 {
                    return kAudioUnitErr_InvalidPropertyValue;
                }
                if self.with_host(|host| host.initialized) {
                    return kAudioUnitErr_Initialized;
                }
                // SAFETY: as above.
                let frames: u32 = unsafe { read(data) };
                // No frames can't be rendered, and the element buffers are sized by it.
                if frames == 0 || frames > MAX_FRAMES_LIMIT {
                    return kAudioUnitErr_InvalidPropertyValue;
                }
                let changed = self
                    .with_host(|host| std::mem::replace(&mut host.max_frames, frames) != frames);
                self.max_frames.store(frames, Ordering::Release);
                if changed {
                    self.property_changed(id, kAudioUnitScope_Global, 0);
                }
                NO_ERR
            }
            kAudioUnitProperty_StreamFormat => {
                if size < 36 {
                    return kAudioUnitErr_InvalidPropertyValue;
                }
                let mut format = AudioStreamBasicDescription {
                    mSampleRate: 0.0,
                    mFormatID: 0,
                    mFormatFlags: 0,
                    mBytesPerPacket: 0,
                    mFramesPerPacket: 0,
                    mBytesPerFrame: 0,
                    mChannelsPerFrame: 0,
                    mBitsPerChannel: 0,
                    mReserved: 0,
                };
                // SAFETY: `size >= 36` was checked, and the description is plain
                // integers and a float at least that long: its first 36 bytes are copied,
                // as AUBase copies them (hosts differ in the padding they count).
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        data.cast::<u8>(),
                        (&mut format as *mut AudioStreamBasicDescription).cast::<u8>(),
                        36,
                    )
                };
                self.set_stream_format(scope, element, format)
            }
            kAudioUnitProperty_SampleRate => {
                if size != 8 {
                    return kAudioUnitErr_InvalidPropertyValue;
                }
                let mut format = match self.stream_format(scope, element) {
                    Ok(format) => format,
                    Err(status) => return status,
                };
                // SAFETY: as above.
                format.mSampleRate = unsafe { read(data) };
                self.set_stream_format(scope, element, format)
            }
            kAudioUnitProperty_AudioChannelLayout => {
                // SAFETY: `data` holds `size` bytes (the caller's guarantee).
                let Some(layout) = (unsafe { Layout::read(data, size) }) else {
                    return kAudioUnitErr_InvalidPropertyValue;
                };
                let result = self.set_channel_layout(scope, element, layout);
                if result == NO_ERR {
                    self.property_changed(id, scope, element);
                }
                result
            }
            kAudioUnitProperty_ClassInfo => {
                if size != ptr {
                    return kAudioUnitErr_InvalidPropertyValue;
                }
                if scope != kAudioUnitScope_Global {
                    return kAudioUnitErr_InvalidScope;
                }
                // SAFETY: as above; the value is the host's property list, null or
                // live for the call.
                unsafe { self.restore_state(read::<*const c_void>(data)) }
            }
            kAudioUnitProperty_AllParameterMIDIMappings
            | kAudioUnitProperty_AddParameterMIDIMapping
            | kAudioUnitProperty_RemoveParameterMIDIMapping
            | kAudioUnitProperty_HotMapParameterMIDIMapping => {
                if scope != kAudioUnitScope_Global {
                    return kAudioUnitErr_InvalidScope;
                }
                // SAFETY: `data` holds `size` bytes (the caller's guarantee).
                unsafe { self.set_midi_mappings(id, data, size) }
            }
            kAudioUnitProperty_PresentPreset => {
                if size != size_of::<AUPreset>() {
                    return kAudioUnitErr_InvalidPropertyValue;
                }
                if scope != kAudioUnitScope_Global {
                    return kAudioUnitErr_InvalidScope;
                }
                // SAFETY: as above.
                let preset: AUPreset = unsafe { read(data) };
                let result = if preset.presetNumber >= 0 {
                    self.load_factory_preset(preset.presetNumber)
                // SAFETY: the host's string, null or live for the call; retained for us.
                } else if let Some(name) = unsafe { retain(preset.presetName) } {
                    self.with_host(|host| {
                        host.preset_number = -1;
                        host.preset_name = name;
                    });
                    NO_ERR
                } else {
                    kAudioUnitErr_InvalidPropertyValue
                };
                if result == NO_ERR {
                    self.property_changed(id, scope, element);
                }
                result
            }
            kAudioUnitProperty_ElementName => {
                if let Err(status) = self.check_element(scope, element) {
                    return status;
                }
                if size != ptr {
                    return kAudioUnitErr_InvalidPropertyValue;
                }
                // SAFETY: as above; a CFString the host lends.
                let name = unsafe { retain(read::<*const CFString>(data)) };
                self.with_host(|host| {
                    if let Some(is_input) = scope_input(scope)
                        && let Some(bus) = host.buses.list_mut(is_input).get_mut(element as usize)
                    {
                        bus.name = name;
                    }
                });
                self.property_changed(id, scope, element);
                NO_ERR
            }
            kAudioUnitProperty_ShouldAllocateBuffer => {
                let Some(is_input) = scope_input(scope) else {
                    return kAudioUnitErr_InvalidScope;
                };
                if let Err(status) = self.check_element(scope, element) {
                    return status;
                }
                if size != 4 {
                    return kAudioUnitErr_InvalidPropertyValue;
                }
                if self.with_host(|host| host.initialized) {
                    return kAudioUnitErr_Initialized;
                }
                // SAFETY: as above.
                let allocate = unsafe { read::<u32>(data) } != 0;
                self.with_host(|host| {
                    host.buses.list_mut(is_input)[element as usize].allocate = allocate
                });
                NO_ERR
            }
            kAudioUnitProperty_HostCallbacks => {
                if scope != kAudioUnitScope_Global {
                    return kAudioUnitErr_InvalidScope;
                }
                let mut callbacks = HostCallbackInfo {
                    hostUserData: std::ptr::null_mut(),
                    beatAndTempoProc: None,
                    musicalTimeLocationProc: None,
                    transportStateProc: None,
                    transportStateProc2: None,
                };
                let available = size.min(size_of::<HostCallbackInfo>());
                // SAFETY: `available` is at most `size`, which `data` holds, and at most
                // the struct, whose fields (optional function pointers and a raw pointer)
                // take any bytes: as much of it as the host gave is copied.
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        data.cast::<u8>(),
                        (&mut callbacks as *mut HostCallbackInfo).cast::<u8>(),
                        available,
                    )
                };
                let changed = self.render_config.update(|config| {
                    let before = config.host_callbacks;
                    config.host_callbacks = callbacks;
                    // SAFETY: both are fully initialised (zeroed, then copied into) structs
                    // of pointers, with no padding between or after the five fields.
                    unsafe { as_bytes(&before) != as_bytes(&callbacks) }
                });
                if changed {
                    self.property_changed(id, scope, element);
                }
                NO_ERR
            }
            kAudioUnitProperty_ContextName | kAudioUnitProperty_NickName => {
                if size != ptr {
                    return kAudioUnitErr_InvalidPropertyValue;
                }
                if scope != kAudioUnitScope_Global {
                    return kAudioUnitErr_InvalidScope;
                }
                // SAFETY: as above.
                let name = unsafe { retain(read::<*const CFString>(data)) };
                let is_context = id == kAudioUnitProperty_ContextName;
                self.with_host(|host| {
                    if is_context {
                        host.context_name = name;
                    } else {
                        host.nick_name = name;
                    }
                });
                self.property_changed(id, scope, element);
                if is_context && let Some(track) = &self.engine.caps.track_info {
                    track.changed();
                }
                NO_ERR
            }
            _ => {
                // SAFETY: the caller's guarantee, passed on.
                let result = unsafe { self.set_unit_property(id, scope, data, size) };
                if result == NO_ERR {
                    self.property_changed(id, scope, element);
                }
                result
            }
        }
    }

    /// The properties `AUBase` leaves to a unit.
    ///
    /// # Safety
    ///
    /// As [`set_property`](Self::set_property): `data` holds `size` bytes of a value of
    /// property `id`.
    unsafe fn set_unit_property(
        self: &Arc<Self>,
        id: u32,
        scope: u32,
        data: *const c_void,
        size: usize,
    ) -> OSStatus {
        if scope != kAudioUnitScope_Global {
            return kAudioUnitErr_InvalidProperty;
        }
        match id {
            kAudioUnitProperty_AUHostIdentifier => {
                if size < size_of::<HostIdentifier>() {
                    return kAudioUnitErr_InvalidPropertyValue;
                }
                // SAFETY: `data` holds `size` bytes (the caller's guarantee), checked to
                // be at least the value read. The same holds for every `read` below,
                // each after its own size check.
                let identifier: HostIdentifier = unsafe { read(data) };
                // SAFETY: null or the host's name, live for the call.
                let name = unsafe { read_cf_string(identifier.name) };
                self.host_identifier.set(name);
                NO_ERR
            }
            kAudioUnitProperty_BypassEffect => {
                // As `property_info` answers: without a bypass parameter nothing here
                // would bypass, and the host bypasses the insert its own way.
                if self.engine.table().bypass.is_none() {
                    return kAudioUnitErr_InvalidProperty;
                }
                if size < 4 {
                    return kAudioUnitErr_InvalidPropertyValue;
                }
                // SAFETY: as above.
                let bypass = unsafe { read::<u32>(data) } != 0;
                let was = self.engine.bypass.load(Ordering::Acquire);
                let initialized = self.with_host(|host| host.initialized);
                if bypass != was {
                    if !bypass && initialized {
                        // Resuming from bypass starts from clean state.
                        self.engine.reset();
                    }
                    self.set_bypass(bypass);
                }
                NO_ERR
            }
            kAudioUnitProperty_OfflineRender => {
                if size < 4 {
                    return kAudioUnitErr_InvalidPropertyValue;
                }
                // SAFETY: as above.
                let offline = unsafe { read::<u32>(data) } != 0;
                if self.with_host(|host| std::mem::replace(&mut host.offline, offline)) != offline {
                    self.engine.apply_render_mode(offline);
                }
                NO_ERR
            }
            kAudioUnitProperty_MIDIOutputCallbackInfo
            | kMusicDeviceProperty_SupportsStartStopNote
                if crate::quirks::read_only_writes_are_accepted() =>
            {
                NO_ERR
            }
            kAudioUnitProperty_MIDIOutputEventListCallback => {
                if size < size_of::<*const c_void>() {
                    return kAudioUnitErr_InvalidPropertyValue;
                }
                // SAFETY: as above, the property's value is a pointer: the host's
                // `AUMIDIEventListBlock`, live for the call, or null.
                let block = unsafe { crate::render::copy_block(read::<*const c_void>(data)) };
                // A render may be calling the old block now: it's released when the unit
                // uninitializes.
                let old = self
                    .render_config
                    .update(|config| std::mem::replace(&mut config.midi_block, block));
                if !old.is_null() {
                    self.retired_midi_blocks.lock().push(old);
                }
                NO_ERR
            }
            kAudioUnitProperty_HostMIDIProtocol => {
                if size < 4 {
                    return kAudioUnitErr_InvalidPropertyValue;
                }
                // SAFETY: as above.
                let protocol = MIDIProtocolID(unsafe { read::<i32>(data) });
                if protocol != MIDIProtocolID::Protocol_1_0
                    && protocol != MIDIProtocolID::Protocol_2_0
                {
                    return kAudioUnitErr_InvalidPropertyValue;
                }
                // Fixed while initialized: the plugin was told what it may send.
                if self.with_host(|host| host.initialized)
                    && protocol != self.engine.host_midi_protocol()
                {
                    return kAudioUnitErr_Initialized;
                }
                self.engine.set_host_midi_protocol(protocol);
                NO_ERR
            }
            kAudioUnitProperty_MIDIOutputCallback => {
                if size < size_of::<AUMIDIOutputCallbackStruct>() {
                    return kAudioUnitErr_InvalidPropertyValue;
                }
                // SAFETY: as above.
                let callback = unsafe { read(data) };
                self.render_config
                    .update(|config| config.midi_callback = callback);
                NO_ERR
            }
            _ => kAudioUnitErr_InvalidProperty,
        }
    }

    /// `AudioUnitSetProperty` with null data: `AUBase::DispatchRemovePropertyValue`.
    fn remove_property(self: &Arc<Self>, id: u32, scope: u32, element: u32) -> OSStatus {
        match id {
            kAudioUnitProperty_AudioChannelLayout => {
                let Some(is_input) = scope_input(scope) else {
                    return kAudioUnitErr_InvalidScope;
                };
                if let Err(status) = self.check_element(scope, element) {
                    return status;
                }
                self.with_host(|host| {
                    host.buses.list_mut(is_input)[element as usize].layout = None
                });
                self.reorder_channels();
                self.property_changed(id, scope, element);
                NO_ERR
            }
            kAudioUnitProperty_HostCallbacks => {
                if scope != kAudioUnitScope_Global {
                    return kAudioUnitErr_InvalidScope;
                }
                let had = self.render_config.update(|config| {
                    let had = config.host_callbacks.beatAndTempoProc.is_some()
                        || config.host_callbacks.musicalTimeLocationProc.is_some()
                        || config.host_callbacks.transportStateProc.is_some()
                        || config.host_callbacks.transportStateProc2.is_some()
                        || !config.host_callbacks.hostUserData.is_null();
                    config.host_callbacks = HostCallbackInfo {
                        hostUserData: std::ptr::null_mut(),
                        beatAndTempoProc: None,
                        musicalTimeLocationProc: None,
                        transportStateProc: None,
                        transportStateProc2: None,
                    };
                    had
                });
                if had {
                    self.property_changed(id, scope, element);
                }
                NO_ERR
            }
            kAudioUnitProperty_ContextName | kAudioUnitProperty_NickName => {
                if scope != kAudioUnitScope_Global {
                    return kAudioUnitErr_InvalidScope;
                }
                let is_context = id == kAudioUnitProperty_ContextName;
                self.with_host(|host| {
                    if is_context {
                        host.context_name = None;
                    } else {
                        host.nick_name = None;
                    }
                });
                self.property_changed(id, scope, element);
                if is_context && let Some(track) = &self.engine.caps.track_info {
                    track.changed();
                }
                NO_ERR
            }
            _ => kAudioUnitErr_InvalidPropertyValue,
        }
    }

    fn set_stream_format(
        &self,
        scope: u32,
        element: u32,
        format: AudioStreamBasicDescription,
    ) -> OSStatus {
        if let Err(status) = self.check_element(scope, element) {
            return status;
        }
        if !is_sane(&format) {
            return kAudioUnitErr_FormatNotSupported;
        }
        let precision_ok =
            elements::sample_bytes(&format) == 4 || self.engine.caps.takes_64_bit_samples();
        let valid = is_float(&format)
            && precision_ok
            && match scope_input(scope) {
                Some(is_input) => self.with_host(|host| {
                    host.buses.valid_channels(
                        is_input,
                        element as usize,
                        format.mChannelsPerFrame,
                        host.initialized,
                    )
                }),
                None => true,
            };
        if !valid {
            return kAudioUnitErr_FormatNotSupported;
        }
        let current = match self.stream_format(scope, element) {
            Ok(current) => current,
            Err(status) => return status,
        };
        if same_format(&current, &format) {
            return NO_ERR;
        }
        // The plugin is active at the formats it was initialized with, and the render's
        // buffers are sized for them: a new one waits for `Uninitialize`, as in `AUBase`.
        if self.with_host(|host| host.initialized) {
            return kAudioUnitErr_Initialized;
        }
        if !self.format_writable(scope, element) {
            return kAudioUnitErr_PropertyNotWritable;
        }
        self.with_host(|host| {
            let target = match scope {
                kAudioUnitScope_Input => host.buses.inputs.get_mut(element as usize),
                kAudioUnitScope_Output => host.buses.outputs.get_mut(element as usize),
                _ => host.buses.outputs.first_mut(),
            };
            if let Some(target) = target {
                target.set_format(format);
            }
        });
        self.property_changed(kAudioUnitProperty_StreamFormat, scope, element);
        NO_ERR
    }

    /// The tag the host picked for an element: any of the plugin's of the element's width
    /// (only the channel order changes while initialized; another layout waits for the
    /// host to uninitialize).
    fn set_channel_layout(&self, scope: u32, element: u32, layout: Layout) -> OSStatus {
        let Some(is_input) = scope_input(scope) else {
            return kAudioUnitErr_InvalidScope;
        };
        if let Err(status) = self.check_element(scope, element) {
            return status;
        }
        let has_port = self.with_host(|host| host.buses.ports(is_input).len() > element as usize);
        if !has_port {
            // A placeholder takes no layout (`AUBase` with no tags).
            let channels =
                self.with_host(|host| host.buses.list(is_input)[element as usize].channels());
            return if layout.channels() != channels {
                kAudioUnitErr_InvalidPropertyValue
            } else {
                kAudioUnitErr_InvalidProperty
            };
        }
        let tag = layouts::tag_of(&layout);
        if tag == 0 {
            return kAudioUnitErr_InvalidPropertyValue;
        }
        let result = self.with_host(|host| {
            let index = element as usize;
            let channels = host.buses.list(is_input)[index].channels();
            if tag_channels(tag) != channels
                || host
                    .buses
                    .layout_for_tag(is_input, index, tag, channels)
                    .is_none()
            {
                return kAudioUnitErr_InvalidPropertyValue;
            }
            if host.initialized && !host.buses.ports(is_input)[index].layout.has_tag(tag) {
                return kAudioUnitErr_Initialized;
            }
            host.buses.list_mut(is_input)[index].layout = Some(Layout::of_tag(tag));
            NO_ERR
        });
        if result == NO_ERR {
            self.reorder_channels();
        }
        result
    }

    /// The active block hands the plugin its channels in the order the layouts now say.
    fn reorder_channels(&self) {
        let host = self.enter();
        let side = host.borrow();
        if let Some(kernel) = self.engine.lock_proc().kernel.as_mut() {
            kernel.reorder(&side.buses);
        }
    }

    fn set_source(&self, element: u32, source: InputSource) -> Result<(), OSStatus> {
        self.with_host(|host| {
            let input = host
                .buses
                .inputs
                .get_mut(element as usize)
                .ok_or(kAudioUnitErr_InvalidElement)?;
            input.connected = matches!(source, InputSource::Connection(_));
            Ok::<(), OSStatus>(())
        })?;
        // Under the processor lock: no render is reading the sources.
        if let Some(slot) = self
            .engine
            .lock_proc()
            .render
            .sources
            .get_mut(element as usize)
        {
            *slot = source;
        }
        Ok(())
    }

    fn set_connection(self: &Arc<Self>, connection: AudioUnitConnection) -> OSStatus {
        let element = connection.destInputNumber;
        if let Err(status) = self.check_element(kAudioUnitScope_Input, element) {
            return status;
        }
        if connection.sourceAudioUnit.is_null() {
            if let Err(status) = self.set_source(element, InputSource::None) {
                return status;
            }
        } else {
            let mut format = std::mem::MaybeUninit::<AudioStreamBasicDescription>::zeroed();
            let mut size = size_of::<AudioStreamBasicDescription>() as u32;
            // SAFETY: the source unit the host names, asked for its output's format.
            let status = unsafe {
                AudioUnitGetProperty(
                    connection.sourceAudioUnit,
                    kAudioUnitProperty_StreamFormat,
                    kAudioUnitScope_Output,
                    connection.sourceOutputNumber,
                    std::ptr::NonNull::new_unchecked(format.as_mut_ptr().cast()),
                    std::ptr::NonNull::from(&mut size),
                )
            };
            if status != NO_ERR {
                return status;
            }
            // SAFETY: the source wrote its format.
            let format = unsafe { format.assume_init() };
            if let Err(status) = self.connect(connection, format) {
                return status;
            }
        }
        self.property_changed(
            kAudioUnitProperty_MakeConnection,
            kAudioUnitScope_Input,
            element,
        );
        NO_ERR
    }

    /// Connects an input element to `connection`'s source, whose output has `format`. A
    /// format the element can't take leaves it with the source it had.
    pub(crate) fn connect(
        &self,
        connection: AudioUnitConnection,
        format: AudioStreamBasicDescription,
    ) -> Result<(), OSStatus> {
        let element = connection.destInputNumber;
        let previous = self.source(element);
        // The format can't be written while connected, so the source comes out first.
        self.set_source(element, InputSource::None)?;
        let status = self.set_stream_format(kAudioUnitScope_Input, element, format);
        if status != NO_ERR {
            self.set_source(element, previous)?;
            return Err(status);
        }
        self.set_source(element, InputSource::Connection(connection))
    }

    pub(crate) fn source(&self, element: u32) -> InputSource {
        self.engine
            .lock_proc()
            .render
            .sources
            .get(element as usize)
            .copied()
            .unwrap_or(InputSource::None)
    }

    /// A host's element count: the plugin's bus set with that many ports.
    fn set_bus_count(&self, scope: u32, count: u32) -> OSStatus {
        if self.with_host(|host| host.initialized) {
            return kAudioUnitErr_Initialized;
        }
        let Some(is_input) = scope_input(scope) else {
            return kAudioUnitErr_InvalidScope;
        };
        if count == elements::Buses::port_count(&self.engine.sources, is_input) {
            return NO_ERR;
        }
        let Some(sets) = self.engine.sources.bus_sets.clone() else {
            return kAudioUnitErr_PropertyNotWritable;
        };
        let Some(chosen) = self.with_host(|host| {
            host.buses
                .bus_set_for(&self.engine.sources, is_input, count)
        }) else {
            return kAudioUnitErr_FormatNotSupported;
        };
        let selected = {
            let _scanning = self.scanning_ports();
            sets.select(chosen)
        };
        if !selected {
            return kAudioUnitErr_FormatNotSupported;
        }
        if elements::Buses::port_count(&self.engine.sources, is_input) != count {
            // The set said one thing and the plugin did another: describe what it did.
            self.rescan_ports(None);
            return kAudioUnitErr_FormatNotSupported;
        }
        self.rescan_ports(Some(scope));
        NO_ERR
    }

    /// `kAudioUnitProperty_BypassEffect`: the plugin's bypass parameter, which parameter
    /// listeners hear about too (Live shows the parameter, not the property).
    fn set_bypass(&self, bypass: bool) {
        self.engine.bypass.store(bypass, Ordering::Release);
        let table = self.engine.table();
        let Some(param) = table.bypass.and_then(|id| table.get(id)) else {
            return;
        };
        let value = if bypass {
            param.info.max_value
        } else {
            param.info.min_value
        };
        if self.set_parameter(param.id, kAudioUnitScope_Global, 0, value as f32, 0) == NO_ERR {
            crate::quirks::bypass_property_change(self, param.id);
        }
    }

    // Listeners.

    pub(crate) fn add_listener(
        &self,
        property: u32,
        proc: Option<PropertyListener>,
        user_data: *mut c_void,
    ) -> OSStatus {
        self.with_host(|host| {
            host.listeners.push(Listener {
                property,
                proc,
                user_data,
            })
        });
        NO_ERR
    }

    pub(crate) fn remove_listener(
        &self,
        property: u32,
        proc: Option<PropertyListener>,
        user_data: Option<*mut c_void>,
    ) -> OSStatus {
        let same = |a: Option<PropertyListener>, b: Option<PropertyListener>| {
            a.map(|a| a as usize) == b.map(|b| b as usize)
        };
        self.with_host(|host| {
            host.listeners.retain(|listener| {
                !(listener.property == property
                    && same(listener.proc, proc)
                    && user_data.is_none_or(|data| data == listener.user_data))
            })
        });
        NO_ERR
    }

    pub(crate) fn add_render_notify(
        &self,
        render: Option<RenderCallback>,
        context: *mut c_void,
    ) -> OSStatus {
        if render.is_none() {
            return PARAM_ERR;
        }
        self.render_config.update(|config| {
            let exists = config
                .notifies()
                .iter()
                .any(|known| same_notify(known, render, context));
            if exists || config.add_notify((render, context)) {
                NO_ERR
            } else {
                MEM_FULL_ERR
            }
        })
    }

    pub(crate) fn remove_render_notify(
        &self,
        render: Option<RenderCallback>,
        context: *mut c_void,
    ) -> OSStatus {
        self.render_config.update(|config| {
            config.retain_notifies(|known| !same_notify(known, render, context));
        });
        NO_ERR
    }
}

/// Whether `known` is the notify the host names by its callback and context.
fn same_notify(known: &Notify, render: Option<RenderCallback>, context: *mut c_void) -> bool {
    known.0.map(|f| f as usize) == render.map(|f| f as usize) && known.1 == context
}

/// A value's bytes, for comparing plain C structs.
///
/// # Safety
///
/// `T` must have no padding whose contents matter.
unsafe fn as_bytes<T>(value: &T) -> &[u8] {
    // SAFETY: guaranteed by the caller.
    unsafe { std::slice::from_raw_parts((value as *const T).cast::<u8>(), size_of::<T>()) }
}
