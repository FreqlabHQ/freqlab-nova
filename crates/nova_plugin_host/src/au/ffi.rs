//! The parts of AudioToolbox and CoreFoundation the AU host uses, declared by hand
//! (from the macOS SDK headers: AudioComponent.h, AUComponent.h, AudioUnitProperties.h,
//! MusicDevice.h, CFBundle.h).

#![expect(
    non_upper_case_globals,
    non_snake_case,
    reason = "named as the SDK headers name them"
)]

use std::ffi::{c_char, c_void};

pub(crate) type OSStatus = i32;
pub(crate) type AudioComponent = *mut c_void;
pub(crate) type AudioUnit = *mut c_void;
pub(crate) type CFTypeRef = *const c_void;
pub(crate) type CFStringRef = *const c_void;
pub(crate) type CFURLRef = *const c_void;
pub(crate) type CFBundleRef = *mut c_void;
pub(crate) type CFDataRef = *const c_void;
pub(crate) type CFArrayRef = *const c_void;
pub(crate) type CFIndex = isize;

pub(crate) const kAudioUnitErr_InvalidProperty: OSStatus = -10879;
pub(crate) const kAudioUnitErr_PropertyNotWritable: OSStatus = -10865;

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct AudioComponentDescription {
    pub(crate) componentType: u32,
    pub(crate) componentSubType: u32,
    pub(crate) componentManufacturer: u32,
    pub(crate) componentFlags: u32,
    pub(crate) componentFlagsMask: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct AudioStreamBasicDescription {
    pub(crate) mSampleRate: f64,
    pub(crate) mFormatID: u32,
    pub(crate) mFormatFlags: u32,
    pub(crate) mBytesPerPacket: u32,
    pub(crate) mFramesPerPacket: u32,
    pub(crate) mBytesPerFrame: u32,
    pub(crate) mChannelsPerFrame: u32,
    pub(crate) mBitsPerChannel: u32,
    pub(crate) mReserved: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct AudioBuffer {
    pub(crate) mNumberChannels: u32,
    pub(crate) mDataByteSize: u32,
    pub(crate) mData: *mut c_void,
}

/// Variable length: `mNumberBuffers` buffers follow the count.
#[repr(C)]
pub(crate) struct AudioBufferList {
    pub(crate) mNumberBuffers: u32,
    pub(crate) mBuffers: [AudioBuffer; 1],
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct SMPTETime {
    pub(crate) mSubframes: i16,
    pub(crate) mSubframeDivisor: i16,
    pub(crate) mCounter: u32,
    pub(crate) mType: u32,
    pub(crate) mFlags: u32,
    pub(crate) mHours: i16,
    pub(crate) mMinutes: i16,
    pub(crate) mSeconds: i16,
    pub(crate) mFrames: i16,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct AudioTimeStamp {
    pub(crate) mSampleTime: f64,
    pub(crate) mHostTime: u64,
    pub(crate) mRateScalar: f64,
    pub(crate) mWordClockTime: u64,
    pub(crate) mSMPTETime: SMPTETime,
    pub(crate) mFlags: u32,
    pub(crate) mReserved: u32,
}

pub(crate) type AURenderCallback = unsafe extern "C" fn(
    refcon: *mut c_void,
    flags: *mut u32,
    timestamp: *const AudioTimeStamp,
    bus: u32,
    frames: u32,
    data: *mut AudioBufferList,
) -> OSStatus;

#[repr(C)]
pub(crate) struct AURenderCallbackStruct {
    pub(crate) inputProc: Option<AURenderCallback>,
    pub(crate) inputProcRefCon: *mut c_void,
}

#[repr(C)]
pub(crate) struct AudioUnitParameterInfo {
    pub(crate) name: [c_char; 52],
    pub(crate) unitName: CFStringRef,
    pub(crate) clumpID: u32,
    pub(crate) cfNameString: CFStringRef,
    pub(crate) unit: u32,
    pub(crate) minValue: f32,
    pub(crate) maxValue: f32,
    pub(crate) defaultValue: f32,
    pub(crate) flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct AUPreset {
    pub(crate) presetNumber: i32,
    pub(crate) presetName: CFStringRef,
}

#[repr(C)]
pub(crate) struct AudioUnitParameterStringFromValue {
    pub(crate) inParamID: u32,
    pub(crate) inValue: *const f32,
    pub(crate) outString: CFStringRef,
}

#[repr(C)]
pub(crate) struct AudioUnitParameterValueFromString {
    pub(crate) inParamID: u32,
    pub(crate) inString: CFStringRef,
    pub(crate) outValue: f32,
}

pub(crate) type BeatAndTempo =
    unsafe extern "C" fn(data: *mut c_void, beat: *mut f64, tempo: *mut f64) -> OSStatus;
pub(crate) type MusicalTimeLocation = unsafe extern "C" fn(
    data: *mut c_void,
    delta_to_next_beat: *mut u32,
    numerator: *mut f32,
    denominator: *mut u32,
    measure_downbeat: *mut f64,
) -> OSStatus;
pub(crate) type TransportState = unsafe extern "C" fn(
    data: *mut c_void,
    playing: *mut u8,
    changed: *mut u8,
    sample: *mut f64,
    cycling: *mut u8,
    cycle_start: *mut f64,
    cycle_end: *mut f64,
) -> OSStatus;
pub(crate) type TransportState2 = unsafe extern "C" fn(
    data: *mut c_void,
    playing: *mut u8,
    recording: *mut u8,
    changed: *mut u8,
    sample: *mut f64,
    cycling: *mut u8,
    cycle_start: *mut f64,
    cycle_end: *mut f64,
) -> OSStatus;

#[repr(C)]
pub(crate) struct HostCallbackInfo {
    pub(crate) hostUserData: *mut c_void,
    pub(crate) beatAndTempoProc: Option<BeatAndTempo>,
    pub(crate) musicalTimeLocationProc: Option<MusicalTimeLocation>,
    pub(crate) transportStateProc: Option<TransportState>,
    pub(crate) transportStateProc2: Option<TransportState2>,
}

#[repr(C)]
pub(crate) struct AudioUnitCocoaViewInfo {
    pub(crate) mCocoaAUViewBundleLocation: CFURLRef,
    pub(crate) mCocoaAUViewClass: [CFStringRef; 1],
}

pub(crate) type AudioUnitPropertyListenerProc =
    unsafe extern "C" fn(refcon: *mut c_void, unit: AudioUnit, id: u32, scope: u32, element: u32);

pub(crate) type AUMIDIOutputCallback = unsafe extern "C" fn(
    user_data: *mut c_void,
    timestamp: *const AudioTimeStamp,
    output: u32,
    packets: *const c_void,
) -> OSStatus;

#[repr(C)]
pub(crate) struct AUMIDIOutputCallbackStruct {
    pub(crate) midiOutputCallback: Option<AUMIDIOutputCallback>,
    pub(crate) userData: *mut c_void,
}

/// `AudioUnitParameter` and `AudioUnitProperty` (the same layout): what an
/// [`AudioUnitEvent`] is about.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct AudioUnitEventTarget {
    pub(crate) mAudioUnit: AudioUnit,
    /// The parameter ID, or the property ID for a property event.
    pub(crate) mID: u32,
    pub(crate) mScope: u32,
    pub(crate) mElement: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct AudioUnitEvent {
    pub(crate) mEventType: u32,
    pub(crate) mArgument: AudioUnitEventTarget,
}

pub(crate) type AUEventListenerRef = *mut c_void;

pub(crate) type DispatchQueue = *mut c_void;

pub(crate) const kAudioUnitEvent_ParameterValueChange: u32 = 0;
pub(crate) const kAudioUnitEvent_BeginParameterChangeGesture: u32 = 1;
pub(crate) const kAudioUnitEvent_EndParameterChangeGesture: u32 = 2;

#[repr(C)]
pub(crate) struct AudioUnitParameterNameInfo {
    pub(crate) inID: u32,
    pub(crate) inDesiredLength: i32,
    pub(crate) outName: CFStringRef,
}

pub(crate) type AudioComponentFactoryFunction =
    unsafe extern "C" fn(desc: *const AudioComponentDescription) -> *mut c_void;

pub(crate) const kAudioUnitScope_Global: u32 = 0;
pub(crate) const kAudioUnitScope_Input: u32 = 1;
pub(crate) const kAudioUnitScope_Output: u32 = 2;

pub(crate) const kAudioUnitProperty_ClassInfo: u32 = 0;
pub(crate) const kAudioUnitProperty_ParameterList: u32 = 3;
pub(crate) const kAudioUnitProperty_ParameterInfo: u32 = 4;
pub(crate) const kAudioUnitProperty_StreamFormat: u32 = 8;
pub(crate) const kAudioUnitProperty_AudioChannelLayout: u32 = 19;
pub(crate) const kAudioUnitProperty_ElementCount: u32 = 11;
pub(crate) const kAudioUnitProperty_Latency: u32 = 12;
pub(crate) const kAudioUnitProperty_MaximumFramesPerSlice: u32 = 14;
pub(crate) const kAudioUnitProperty_TailTime: u32 = 20;
pub(crate) const kAudioUnitProperty_SetRenderCallback: u32 = 23;
pub(crate) const kAudioUnitProperty_FactoryPresets: u32 = 24;
pub(crate) const kAudioUnitProperty_HostCallbacks: u32 = 27;
pub(crate) const kAudioUnitProperty_CocoaUI: u32 = 31;
pub(crate) const kAudioUnitProperty_ParameterStringFromValue: u32 = 33;
pub(crate) const kAudioUnitProperty_PresentPreset: u32 = 36;
pub(crate) const kAudioUnitProperty_OfflineRender: u32 = 37;
pub(crate) const kAudioUnitProperty_ParameterValueFromString: u32 = 38;
pub(crate) const kAudioUnitProperty_MIDIOutputCallbackInfo: u32 = 47;
pub(crate) const kAudioUnitProperty_MIDIOutputCallback: u32 = 48;
pub(crate) const kAudioUnitProperty_SupportsMPE: u32 = 58;
pub(crate) const kAudioUnitProperty_ParameterValueStrings: u32 = 16;
pub(crate) const kAudioUnitProperty_ParameterClumpName: u32 = 35;
pub(crate) const kAudioUnitProperty_MIDIOutputEventListCallback: u32 = 63;
pub(crate) const kAudioUnitProperty_AudioUnitMIDIProtocol: u32 = 64;
pub(crate) const kAudioUnitProperty_HostMIDIProtocol: u32 = 65;
pub(crate) const kAudioUnitParameterFlag_HasClump: u32 = 1 << 20;
pub(crate) const kAudioUnitClumpID_System: u32 = 0;

pub(crate) const kAudioUnitParameterFlag_MeterReadOnly: u32 = 1 << 15;
pub(crate) const kAudioUnitParameterFlag_ValuesHaveStrings: u32 = 1 << 21;
pub(crate) const kAudioUnitParameterFlag_NonRealTime: u32 = 1 << 24;
pub(crate) const kAudioUnitParameterFlag_ExpertMode: u32 = 1 << 26;
pub(crate) const kAudioUnitParameterFlag_HasCFNameString: u32 = 1 << 27;
pub(crate) const kAudioUnitParameterFlag_CFNameRelease: u32 = 1 << 4;
pub(crate) const kAudioUnitParameterFlag_IsWritable: u32 = 1 << 31;
pub(crate) const kAudioUnitParameterUnit_Indexed: u32 = 1;
pub(crate) const kAudioUnitParameterUnit_Boolean: u32 = 2;

pub(crate) const kAudioFormatLinearPCM: u32 = u32::from_be_bytes(*b"lpcm");
pub(crate) const kAudioFormatFlagIsFloat: u32 = 1 << 0;
pub(crate) const kAudioFormatFlagIsPacked: u32 = 1 << 3;
pub(crate) const kAudioFormatFlagIsNonInterleaved: u32 = 1 << 5;
pub(crate) const kAudioTimeStampSampleTimeValid: u32 = 1 << 0;

pub(crate) const kCFStringEncodingUTF8: u32 = 0x0800_0100;
/// `kCFNumberSInt64Type`.
pub(crate) const kCFNumberSInt64Type: CFIndex = 4;
pub(crate) const kCFPropertyListBinaryFormat_v1_0: CFIndex = 200;
pub(crate) const kCFPropertyListImmutable: usize = 0;

pub(crate) const kAudioComponentFlag_IsV3AudioUnit: u32 = 4;
pub(crate) const kAudioComponentFlag_RequiresAsyncInstantiation: u32 = 8;
pub(crate) const kAudioComponentFlag_CanLoadInProcess: u32 = 0x10;
pub(crate) const kAudioComponentInstantiation_LoadOutOfProcess: u32 = 1;
pub(crate) const kAudioComponentInstantiation_LoadInProcess: u32 = 2;
pub(crate) const kAudioUnitProperty_RequestViewController: u32 = 56;
pub(crate) const kAudioUnitProperty_LoadedOutOfProcess: u32 = 62;

/// `void (^)(AudioComponentInstance, OSStatus)`.
pub(crate) type InstantiateBlock = block2::Block<dyn Fn(AudioUnit, OSStatus)>;

#[link(name = "AudioToolbox", kind = "framework")]
unsafe extern "C" {
    pub(crate) fn AudioComponentFindNext(
        component: AudioComponent,
        desc: *const AudioComponentDescription,
    ) -> AudioComponent;
    pub(crate) fn AudioComponentGetDescription(
        component: AudioComponent,
        desc: *mut AudioComponentDescription,
    ) -> OSStatus;
    pub(crate) fn AudioComponentGetVersion(
        component: AudioComponent,
        version: *mut u32,
    ) -> OSStatus;
    pub(crate) fn AudioComponentCopyName(
        component: AudioComponent,
        name: *mut CFStringRef,
    ) -> OSStatus;
    pub(crate) fn AudioComponentInstanceNew(
        component: AudioComponent,
        unit: *mut AudioUnit,
    ) -> OSStatus;
    pub(crate) fn AudioComponentInstanceDispose(unit: AudioUnit) -> OSStatus;
    /// Copies the block and calls it once, on a thread of AudioToolbox's choosing.
    pub(crate) fn AudioComponentInstantiate(
        component: AudioComponent,
        options: u32,
        completion: *const InstantiateBlock,
    );
    pub(crate) fn AudioComponentRegister(
        desc: *const AudioComponentDescription,
        name: CFStringRef,
        version: u32,
        factory: AudioComponentFactoryFunction,
    ) -> AudioComponent;
    pub(crate) fn AudioUnitInitialize(unit: AudioUnit) -> OSStatus;
    pub(crate) fn AudioUnitAddPropertyListener(
        unit: AudioUnit,
        id: u32,
        listener: AudioUnitPropertyListenerProc,
        refcon: *mut c_void,
    ) -> OSStatus;
    pub(crate) fn AudioUnitRemovePropertyListenerWithUserData(
        unit: AudioUnit,
        id: u32,
        listener: AudioUnitPropertyListenerProc,
        refcon: *mut c_void,
    ) -> OSStatus;
    pub(crate) fn AudioUnitUninitialize(unit: AudioUnit) -> OSStatus;
    pub(crate) fn AudioUnitGetPropertyInfo(
        unit: AudioUnit,
        id: u32,
        scope: u32,
        element: u32,
        size: *mut u32,
        writable: *mut u8,
    ) -> OSStatus;
    pub(crate) fn AudioUnitGetProperty(
        unit: AudioUnit,
        id: u32,
        scope: u32,
        element: u32,
        data: *mut c_void,
        size: *mut u32,
    ) -> OSStatus;
    pub(crate) fn AudioUnitSetProperty(
        unit: AudioUnit,
        id: u32,
        scope: u32,
        element: u32,
        data: *const c_void,
        size: u32,
    ) -> OSStatus;
    pub(crate) fn AudioUnitGetParameter(
        unit: AudioUnit,
        id: u32,
        scope: u32,
        element: u32,
        value: *mut f32,
    ) -> OSStatus;
    pub(crate) fn AudioUnitSetParameter(
        unit: AudioUnit,
        id: u32,
        scope: u32,
        element: u32,
        value: f32,
        offset: u32,
    ) -> OSStatus;
    pub(crate) fn AudioUnitRender(
        unit: AudioUnit,
        flags: *mut u32,
        timestamp: *const AudioTimeStamp,
        bus: u32,
        frames: u32,
        data: *mut AudioBufferList,
    ) -> OSStatus;
    pub(crate) fn AudioUnitReset(unit: AudioUnit, scope: u32, element: u32) -> OSStatus;
    pub(crate) fn MusicDeviceMIDIEvent(
        unit: AudioUnit,
        status: u32,
        data1: u32,
        data2: u32,
        offset: u32,
    ) -> OSStatus;
    pub(crate) fn MusicDeviceSysEx(unit: AudioUnit, data: *const u8, length: u32) -> OSStatus;
    /// `block` is an `AUEventListenerBlock`: `void (^)(void *object, const AudioUnitEvent *,
    /// UInt64 host_time, AudioUnitParameterValue)`.
    pub(crate) fn AUEventListenerCreateWithDispatchQueue(
        listener: *mut AUEventListenerRef,
        notification_interval: f32,
        value_change_granularity: f32,
        queue: DispatchQueue,
        block: *const c_void,
    ) -> OSStatus;
    pub(crate) fn AUEventListenerAddEventType(
        listener: AUEventListenerRef,
        object: *mut c_void,
        event: *const AudioUnitEvent,
    ) -> OSStatus;
    pub(crate) fn AUListenerDispose(listener: AUEventListenerRef) -> OSStatus;
    /// What an AU's own editor calls to change a parameter (it notifies listeners).
    pub(crate) fn AUParameterSet(
        listener: AUEventListenerRef,
        object: *mut c_void,
        parameter: *const AudioUnitEventTarget,
        value: f32,
        offset: u32,
    ) -> OSStatus;
    pub(crate) fn AUEventListenerNotify(
        listener: AUEventListenerRef,
        object: *mut c_void,
        event: *const AudioUnitEvent,
    ) -> OSStatus;
}

// libdispatch (part of libSystem).
unsafe extern "C" {
    pub(crate) fn dispatch_queue_create(label: *const c_char, attr: *const c_void)
    -> DispatchQueue;
    pub(crate) fn dispatch_sync_f(
        queue: DispatchQueue,
        context: *mut c_void,
        work: unsafe extern "C" fn(*mut c_void),
    );
    pub(crate) fn dispatch_release(object: DispatchQueue);
}

// libSystem.
unsafe extern "C" {
    /// Non-zero on the process's main thread.
    pub(crate) fn pthread_main_np() -> i32;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    pub(crate) static kCFRunLoopDefaultMode: CFStringRef;
    /// Runs the calling thread's run loop in `mode` for up to `seconds`.
    pub(crate) fn CFRunLoopRunInMode(
        mode: CFStringRef,
        seconds: f64,
        return_after_source: u8,
    ) -> i32;
    pub(crate) fn CFRelease(value: CFTypeRef);
    pub(crate) fn CFGetTypeID(value: CFTypeRef) -> usize;
    pub(crate) fn CFDictionaryGetTypeID() -> usize;
    pub(crate) fn CFNumberGetTypeID() -> usize;
    pub(crate) fn CFDictionaryGetValue(dictionary: CFTypeRef, key: *const c_void) -> CFTypeRef;
    pub(crate) fn CFNumberGetValue(number: CFTypeRef, kind: CFIndex, value: *mut c_void) -> u8;
    pub(crate) fn CFStringCreateWithBytes(
        allocator: *const c_void,
        bytes: *const u8,
        length: CFIndex,
        encoding: u32,
        external: u8,
    ) -> CFStringRef;
    pub(crate) fn CFStringGetLength(string: CFStringRef) -> CFIndex;
    pub(crate) fn CFStringGetMaximumSizeForEncoding(length: CFIndex, encoding: u32) -> CFIndex;
    pub(crate) fn CFStringGetCString(
        string: CFStringRef,
        buffer: *mut c_char,
        size: CFIndex,
        encoding: u32,
    ) -> u8;
    pub(crate) fn CFURLCreateFromFileSystemRepresentation(
        allocator: *const c_void,
        path: *const u8,
        length: CFIndex,
        directory: u8,
    ) -> CFURLRef;
    pub(crate) fn CFURLGetFileSystemRepresentation(
        url: CFURLRef,
        resolve: u8,
        buffer: *mut u8,
        size: CFIndex,
    ) -> u8;
    pub(crate) fn CFBundleCreate(allocator: *const c_void, url: CFURLRef) -> CFBundleRef;
    pub(crate) fn CFBundleLoadExecutable(bundle: CFBundleRef) -> u8;
    pub(crate) fn CFBundleGetFunctionPointerForName(
        bundle: CFBundleRef,
        name: CFStringRef,
    ) -> *const c_void;
    pub(crate) fn CFArrayGetCount(array: CFArrayRef) -> CFIndex;
    pub(crate) fn CFArrayGetValueAtIndex(array: CFArrayRef, index: CFIndex) -> *const c_void;
    pub(crate) fn CFPropertyListCreateData(
        allocator: *const c_void,
        list: CFTypeRef,
        format: CFIndex,
        options: usize,
        error: *mut *const c_void,
    ) -> CFDataRef;
    pub(crate) fn CFPropertyListCreateWithData(
        allocator: *const c_void,
        data: CFDataRef,
        options: usize,
        format: *mut CFIndex,
        error: *mut *const c_void,
    ) -> CFTypeRef;
    pub(crate) fn CFDataCreate(
        allocator: *const c_void,
        bytes: *const u8,
        length: CFIndex,
    ) -> CFDataRef;
    pub(crate) fn CFDataGetLength(data: CFDataRef) -> CFIndex;
    pub(crate) fn CFDataGetBytePtr(data: CFDataRef) -> *const u8;
}

/// A four-character code from its text (`b"aufx"`).
pub(crate) const fn fourcc(code: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*code)
}

/// The text of a four-character code (`'aufx'`), printable characters only.
pub(crate) fn fourcc_text(code: u32) -> String {
    code.to_be_bytes()
        .iter()
        .map(|&b| {
            if b.is_ascii_graphic() || b == b' ' {
                b as char
            } else {
                '?'
            }
        })
        .collect()
}

/// A CFString's text (empty for null); the caller keeps ownership.
///
/// # Safety
///
/// `string` is null or a live CFString.
pub(crate) unsafe fn cf_string(string: CFStringRef) -> String {
    if string.is_null() {
        return String::new();
    }
    // SAFETY: a live CFString, as the caller promises; the buffer is as large as the
    // size given with it.
    unsafe {
        let length = CFStringGetLength(string);
        let size = CFStringGetMaximumSizeForEncoding(length, kCFStringEncodingUTF8) + 1;
        let mut buffer = vec![0 as c_char; size.max(1) as usize];
        if CFStringGetCString(string, buffer.as_mut_ptr(), size, kCFStringEncodingUTF8) == 0 {
            return String::new();
        }
        std::ffi::CStr::from_ptr(buffer.as_ptr())
            .to_string_lossy()
            .into_owned()
    }
}

/// An owned CFString (released on drop).
pub(crate) struct CfString(pub(crate) CFStringRef);

impl CfString {
    pub(crate) fn new(text: &str) -> Option<Self> {
        // SAFETY: valid UTF-8 bytes.
        let string = unsafe {
            CFStringCreateWithBytes(
                std::ptr::null(),
                text.as_ptr(),
                text.len() as CFIndex,
                kCFStringEncodingUTF8,
                0,
            )
        };
        (!string.is_null()).then_some(Self(string))
    }
}

impl Drop for CfString {
    fn drop(&mut self) {
        // SAFETY: created (owned) by this wrapper.
        unsafe { CFRelease(self.0) };
    }
}
