//! What the objc2 bindings leave out of AUAudioUnit: the render event union and the internal
//! render block, the MIDI event list blocks, and the frameworks reached through
//! `msg_send!` (AVFAudio's formats, CoreAudioKit's view controller).

#![allow(
    non_snake_case,
    reason = "AudioToolbox's fields and functions keep their names"
)]

use std::ffi::{c_char, c_int, c_void};

use block2::DynBlock;

pub(crate) use nova_au_common::sys::*;

pub(crate) use objc2_audio_toolbox::{AURenderEventType, AURenderPullInputBlock};

/// `AURenderEventHeader`: what every render event starts with.
#[repr(C)]
pub(crate) struct RenderEventHeader {
    pub(crate) next: *const RenderEventHeader,
    pub(crate) event_sample_time: AUEventSampleTime,
    pub(crate) event_type: AURenderEventType,
    pub(crate) reserved: u8,
}

/// `AUParameterEvent` (`AURenderEventParameter`, `AURenderEventParameterRamp`).
#[repr(C)]
pub(crate) struct ParameterEvent {
    pub(crate) next: *const RenderEventHeader,
    pub(crate) event_sample_time: AUEventSampleTime,
    pub(crate) event_type: AURenderEventType,
    pub(crate) reserved: [u8; 3],
    pub(crate) ramp_duration_sample_frames: AUAudioFrameCount,
    pub(crate) parameter_address: u64,
    pub(crate) value: f32,
}

/// `AUMIDIEvent` (`AURenderEventMIDI`, `AURenderEventMIDISysEx`). A SysEx message's
/// `length` bytes run on from `data`, as AudioToolbox's own units read them.
#[repr(C)]
pub(crate) struct MidiEvent {
    pub(crate) next: *const RenderEventHeader,
    pub(crate) event_sample_time: AUEventSampleTime,
    pub(crate) event_type: AURenderEventType,
    pub(crate) reserved: u8,
    pub(crate) length: u16,
    pub(crate) cable: u8,
    pub(crate) data: [u8; 3],
}

/// `AUMIDIEventList` (`AURenderEventMIDIEventList`, macOS 12, iOS 15).
#[repr(C)]
pub(crate) struct MidiEventListEvent {
    pub(crate) next: *const RenderEventHeader,
    pub(crate) event_sample_time: AUEventSampleTime,
    pub(crate) event_type: AURenderEventType,
    pub(crate) reserved: u8,
    pub(crate) cable: u8,
    pub(crate) event_list: MIDIEventList,
}

/// `AUInternalRenderBlock`: what the base class's render block calls once it has scheduled
/// the host's parameter and MIDI events (the last but one argument is the first
/// [`RenderEventHeader`], or null).
pub(crate) type InternalRender = dyn Fn(
    *mut u32,
    *const AudioTimeStamp,
    AUAudioFrameCount,
    isize,
    *mut AudioBufferList,
    *const c_void,
    AURenderPullInputBlock,
) -> AUAudioUnitStatus;

/// `AUMIDIEventListBlock`: the host's `MIDIOutputEventListBlock`.
pub(crate) type MidiEventListOut = dyn Fn(AUEventSampleTime, u8, *const MIDIEventList) -> OSStatus;

/// `AUMIDIOutputEventBlock`: the host's MIDI 1.0 byte output block.
pub(crate) type MidiBytesOut = dyn Fn(AUEventSampleTime, u8, isize, *const u8) -> OSStatus;

/// A block of signature `F`, as Objective-C passes it.
pub(crate) type BlockPtr<F> = *mut DynBlock<F>;

/// `AUEventSampleTimeImmediate`: events at it (plus a small offset) start the next render.
pub(crate) const EVENT_SAMPLE_TIME_IMMEDIATE: AUEventSampleTime = 0xffff_ffff_0000_0000_u64 as i64;

/// `kMIDIProtocol_1_0`, `kMIDIProtocol_2_0`.
pub(crate) const MIDI_PROTOCOL_1_0: i32 = 1;
pub(crate) const MIDI_PROTOCOL_2_0: i32 = 2;

// The frameworks reached through the runtime: their classes must be loaded.
#[link(name = "AVFAudio", kind = "framework")]
unsafe extern "C" {}
#[link(name = "CoreAudioKit", kind = "framework")]
unsafe extern "C" {}
#[link(name = "AudioToolbox", kind = "framework")]
unsafe extern "C" {}

#[link(name = "Foundation", kind = "framework")]
unsafe extern "C" {
    /// An app extension's `main`: connects to the extension host and runs the main run loop
    /// (Xcode links extensions with `-e _NSExtensionMain`). Never returns.
    pub(crate) fn NSExtensionMain(argc: c_int, argv: *mut *mut c_char) -> c_int;
}
