//! The unit's notes in the host's terms: the dialects it takes and sends (MIDI 1.0, MPE,
//! MIDI 2.0 as Universal MIDI Packets), and handing it a MIDI 2.0 packet.

use std::sync::OnceLock;

use clap_sys::ext::note_ports::{
    CLAP_NOTE_DIALECT_MIDI, CLAP_NOTE_DIALECT_MIDI_MPE, CLAP_NOTE_DIALECT_MIDI2,
};
use nova_midi::ump::MessageType;

use super::*;

/// `MusicDeviceMIDIEventList` (macOS 12 and later).
pub(super) type EventListFn = unsafe extern "C" fn(AudioUnit, u32, *const OneEventList) -> OSStatus;

/// [`EventListFn`], looked up once: the host runs on macOS versions older than it.
pub(super) fn event_list_fn() -> Option<EventListFn> {
    static FOUND: OnceLock<Option<usize>> = OnceLock::new();
    let address = *FOUND.get_or_init(|| {
        // SAFETY: a NUL-terminated name, looked up in the images already loaded
        // (AudioToolbox is linked).
        let symbol =
            unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"MusicDeviceMIDIEventList".as_ptr()) };
        (!symbol.is_null()).then_some(symbol as usize)
    });
    // SAFETY: the address is AudioToolbox's function, which has this signature.
    address.map(|address| unsafe { std::mem::transmute::<usize, EventListFn>(address) })
}

/// A `MIDIEventList` of one packet, laid out as CoreMIDI declares it (`#pragma pack(4)`):
/// protocol, packet count, then the packet's time stamp, word count and words.
#[repr(C, packed(4))]
pub(super) struct OneEventList {
    protocol: i32,
    packets: u32,
    time_stamp: u64,
    word_count: u32,
    words: [u32; 4],
}

impl OneEventList {
    /// One MIDI 2.0 packet (as many of `words` as its message type has), at the offset
    /// the call gives.
    pub(super) fn midi2(words: [u32; 4]) -> Self {
        Self {
            protocol: MidiProtocol::Midi2.raw(),
            packets: 1,
            time_stamp: 0,
            word_count: MessageType::of(words[0]).words().min(words.len()) as u32,
            words,
        }
    }
}

impl AuInstance {
    /// Whether the unit takes MPE (`kAudioUnitProperty_SupportsMPE`).
    pub fn supports_mpe(&self) -> bool {
        get::<u32>(
            self.raw(),
            kAudioUnitProperty_SupportsMPE,
            kAudioUnitScope_Global,
            0,
        )
        .is_some_and(|supports| supports != 0)
    }

    /// How many MIDI outputs the unit has (`kAudioUnitProperty_MIDIOutputCallbackInfo`:
    /// one name each).
    pub fn midi_outputs(&self) -> u32 {
        let Some(array) = get::<CFArrayRef>(
            self.raw(),
            kAudioUnitProperty_MIDIOutputCallbackInfo,
            kAudioUnitScope_Global,
            0,
        ) else {
            return 0;
        };
        if array.is_null() {
            return 0;
        }
        // SAFETY: an array the property copied out for this call, released after its count
        // is read.
        let count = unsafe {
            let count = CFArrayGetCount(array);
            CFRelease(array);
            count
        };
        u32::try_from(count).unwrap_or(0)
    }

    /// Its MIDI input (for a unit of a kind that takes MIDI) and outputs, with
    /// [`note_dialects`](Self::note_dialects).
    pub fn note_ports(&self) -> crate::NotePorts {
        let (dialects_in, dialects_out) = self.note_dialects();
        crate::NotePorts {
            inputs: u32::from(self.info().description.takes_midi()),
            outputs: self.midi_outputs().min(1),
            dialects_in,
            dialects_out,
        }
    }

    /// The note dialects (`CLAP_NOTE_DIALECT_*`) the unit takes and sends: MIDI 1.0 for a
    /// unit that takes MIDI, MPE when it says it supports it, and MIDI 2.0 when MIDI 2.0
    /// is its protocol and this macOS can hand it packets.
    pub fn note_dialects(&self) -> (u32, u32) {
        let midi2 = self.midi_protocol() == Some(MidiProtocol::Midi2);
        let mut inputs = 0;
        if self.info().description.takes_midi() {
            inputs |= CLAP_NOTE_DIALECT_MIDI;
            if self.supports_mpe() {
                inputs |= CLAP_NOTE_DIALECT_MIDI_MPE;
            }
            if midi2 && event_list_fn().is_some() {
                inputs |= CLAP_NOTE_DIALECT_MIDI2;
            }
        }
        let mut outputs = 0;
        if self.midi_outputs() > 0 {
            outputs |= CLAP_NOTE_DIALECT_MIDI;
            if midi2 {
                outputs |= CLAP_NOTE_DIALECT_MIDI2;
            }
        }
        (inputs, outputs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_packet_is_laid_out_as_coremidi_reads_it() {
        assert_eq!(size_of::<OneEventList>(), 8 + 8 + 4 + 16);
        let list = OneEventList::midi2([0x4090_3c00, 0x8000_0000, 7, 7]);
        // SAFETY: a packed struct of nine 32-bit words' size, read as those words.
        let words: [u32; 9] = unsafe { std::mem::transmute(list) };
        assert_eq!(
            words[..5],
            [2, 1, 0, 0, 2],
            "MIDI 2.0, one packet, now, two words"
        );
        assert_eq!(words[5..7], [0x4090_3c00, 0x8000_0000]);
        assert!(event_list_fn().is_some(), "macOS 12 and later have it");
    }
}
