//! The AudioToolbox, CoreMIDI and CoreAudio declarations both backends use: re-exported
//! from the objc2 bindings, plus the few those leave out (C unions, inline helpers).

#![allow(
    non_snake_case,
    reason = "AudioToolbox's fields and functions keep their names"
)]

use std::ffi::c_void;

pub use objc2_audio_toolbox::*;
pub use objc2_core_audio_types::*;
pub use objc2_core_midi::{
    MIDIEventList, MIDIEventPacket, MIDIPacket, MIDIPacketList, MIDIProtocolID,
};

/// An Apple status code: `0` is success, anything else an error.
pub type OSStatus = i32;

/// `noErr`: success.
pub const NO_ERR: OSStatus = 0;
/// `kAudio_ParamError`.
pub const PARAM_ERR: OSStatus = -50;
/// `kAudio_MemFullError`.
pub const MEM_FULL_ERR: OSStatus = -108;

/// `kMusicDeviceSampleFrameMask_SampleOffset`: the sample offset bits of a MIDI event's
/// offset argument.
pub const SAMPLE_OFFSET_MASK: u32 = 0x00ff_ffff;

/// `kAudioUnitParameterFlag_Global`: deprecated, but `AUBase` units set it on every global
/// parameter.
pub const PARAMETER_FLAG_GLOBAL: u32 = 1;

/// `AudioUnitRenderContext` (macOS 11, iOS 14): what a host's render context observer is
/// told.
#[repr(C)]
#[derive(Debug)]
pub struct RenderContext {
    /// The `os_workgroup_t` the host renders in, or null.
    pub workgroup: *mut c_void,
    /// Reserved by Apple; zero.
    pub reserved: [u32; 6],
}

/// `mach_timebase_info_data_t`: host time ticks to nanoseconds is `numer / denom`.
#[repr(C)]
#[derive(Debug, Default)]
pub struct TimebaseInfo {
    /// Numerator of nanoseconds per tick.
    pub numer: u32,
    /// Denominator of nanoseconds per tick; never 0 once filled in.
    pub denom: u32,
}

unsafe extern "C" {
    /// The host clock's tick length (`mach/mach_time.h`, in libSystem).
    pub fn mach_timebase_info(info: *mut TimebaseInfo) -> i32;
}

/// Nanoseconds per host time tick (`mHostTime`), 1 if the system won't say.
pub fn nanoseconds_per_host_tick() -> f64 {
    let mut info = TimebaseInfo::default();
    // SAFETY: a valid out-parameter.
    let status = unsafe { mach_timebase_info(&mut info) };
    if status == 0 && info.denom != 0 {
        f64::from(info.numer) / f64::from(info.denom)
    } else {
        1.0
    }
}

#[link(name = "CoreMIDI", kind = "framework")]
unsafe extern "C" {
    /// Empties `list` and returns its first packet, to pass to `MIDIPacketListAdd`.
    pub fn MIDIPacketListInit(list: *mut MIDIPacketList) -> *mut MIDIPacket;
    /// Appends `length` bytes at `time` to `list` (of `list_size` bytes), merging into
    /// `current` when it can; returns the packet to pass next, or null when the list is full.
    pub fn MIDIPacketListAdd(
        list: *mut MIDIPacketList,
        list_size: usize,
        current: *mut MIDIPacket,
        time: u64,
        length: usize,
        data: *const u8,
    ) -> *mut MIDIPacket;
    /// Empties `list` for `protocol` (MIDI 1.0 or 2.0 UMP) and returns its first packet,
    /// to pass to `MIDIEventListAdd`.
    pub fn MIDIEventListInit(
        list: *mut MIDIEventList,
        protocol: MIDIProtocolID,
    ) -> *mut MIDIEventPacket;
    /// Appends `word_count` UMP words at `time` to `list` (of `list_size` bytes); returns the
    /// packet to pass next, or null when the list is full.
    pub fn MIDIEventListAdd(
        list: *mut MIDIEventList,
        list_size: usize,
        current: *mut MIDIEventPacket,
        time: u64,
        word_count: usize,
        words: *const u32,
    ) -> *mut MIDIEventPacket;
}

/// `MIDIEventPacketNext` (an inline function in MIDIServices.h): the packet after `packet`.
///
/// # Safety
///
/// `packet` must point at a packet inside a list with another packet after it.
pub unsafe fn midi_event_packet_next(packet: *const MIDIEventPacket) -> *const MIDIEventPacket {
    // SAFETY: guaranteed by the caller; the next packet starts after this one's words.
    unsafe {
        let words = std::ptr::addr_of!((*packet).words).cast::<u32>();
        words.add((*packet).wordCount as usize).cast()
    }
}

/// `MIDIPacketNext` (an inline function in MIDIServices.h): the packet after `packet`. On
/// ARM the next packet starts at the next 4-byte boundary after this one's bytes; on Intel
/// packets are packed end to end.
///
/// # Safety
///
/// `packet` must point at a packet inside a list with another packet after it.
pub unsafe fn midi_packet_next(packet: *const MIDIPacket) -> *const MIDIPacket {
    // SAFETY: guaranteed by the caller: `length` bytes of data belong to this packet, and
    // the next packet's header follows them (after the padding ARM adds). Packed packets
    // start at any address, so the length is read unaligned.
    let end = unsafe {
        let length = std::ptr::addr_of!((*packet).length).read_unaligned();
        std::ptr::addr_of!((*packet).data)
            .cast::<u8>()
            .add(usize::from(length))
    };
    if cfg!(any(target_arch = "arm", target_arch = "aarch64")) {
        end.wrapping_add(end.align_offset(4)).cast()
    } else {
        end.cast()
    }
}

/// Calls `each` with every packet's time stamp and bytes. `[realtime-safe]`
///
/// # Safety
///
/// `list` must be a packet list CoreMIDI built (`MIDIPacketListAdd`), or one laid out the
/// same way.
pub unsafe fn for_each_midi_packet(list: *const MIDIPacketList, mut each: impl FnMut(u64, &[u8])) {
    // SAFETY: guaranteed by the caller: the header, then `numPackets` packets, each with
    // `length` bytes of data and followed by the next (`midi_packet_next`). Packed packets
    // start at any address, so their fields are read unaligned.
    unsafe {
        let count = std::ptr::addr_of!((*list).numPackets).read_unaligned();
        let mut packet = std::ptr::addr_of!((*list).packet).cast::<MIDIPacket>();
        for index in 0..count {
            let length = usize::from(std::ptr::addr_of!((*packet).length).read_unaligned());
            let data = std::ptr::addr_of!((*packet).data).cast::<u8>();
            each(
                std::ptr::addr_of!((*packet).timeStamp).read_unaligned(),
                std::slice::from_raw_parts(data, length),
            );
            if index + 1 < count {
                packet = midi_packet_next(packet);
            }
        }
    }
}

/// A four-character code as text ("aufx"), for logs.
pub fn four_cc(code: u32) -> String {
    code.to_be_bytes()
        .iter()
        .map(|&byte| {
            if byte.is_ascii_graphic() || byte == b' ' {
                byte as char
            } else {
                '?'
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Packets of odd lengths, so the step to the next packet differs between the packed
    /// (Intel) and the aligned (ARM) layout.
    #[test]
    fn packets_are_walked_as_coremidi_laid_them_out() {
        let messages: [(u64, &[u8]); 4] = [
            (1, &[0x90, 60, 100]),
            (2, &[0xc0, 5]),
            (3, &[0xf0, 1, 2, 3, 4, 0xf7]),
            (4, &[0xf8]),
        ];
        let mut storage = [0u64; 64];
        let list = storage.as_mut_ptr().cast::<MIDIPacketList>();
        // SAFETY: the storage is the list's, of the size given to each add.
        unsafe {
            let mut packet = MIDIPacketListInit(list);
            for (time, bytes) in messages {
                packet = MIDIPacketListAdd(
                    list,
                    size_of_val(&storage),
                    packet,
                    time,
                    bytes.len(),
                    bytes.as_ptr(),
                );
                assert!(!packet.is_null());
            }
        }
        let mut seen = Vec::new();
        // SAFETY: the list CoreMIDI just built.
        unsafe { for_each_midi_packet(list, |time, bytes| seen.push((time, bytes.to_vec()))) };
        let expected: Vec<(u64, Vec<u8>)> = messages
            .iter()
            .map(|(time, bytes)| (*time, bytes.to_vec()))
            .collect();
        assert_eq!(seen, expected);
    }
}
