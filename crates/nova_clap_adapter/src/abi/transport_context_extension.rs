//! Nova's transport-context extension: what clap-wrapper's VST3 build reads of the host's
//! transport and CLAP's transport has no field for (system time, timecode, chord, scale,
//! MIDI clock), added to the next block's transport. The ABI is `crate::nova_h`.

use std::sync::atomic::{AtomicI32, AtomicU32, AtomicU64, Ordering};

use clap_sys::plugin::clap_plugin;
use nova_plugin_api::{Chord, FrameRate, PitchSet, Timecode, TransportEvent};

use super::PluginInstanceState;
use super::ffi::ffi_unit;
use crate::nova_h::{
    NovaPluginTransportContext, NovaTransportContext, TIMECODE_DROP_FRAME, TIMECODE_PULL_DOWN,
    TRANSPORT_HAS_CHORD, TRANSPORT_HAS_CLOCK, TRANSPORT_HAS_SCALE, TRANSPORT_HAS_SYSTEM_TIME,
    TRANSPORT_HAS_TIMECODE,
};

/// A chord or scale packed into one word: 0 for none, else the valid bit, the 12-bit mask,
/// the root and the bass plus one (0 for the root).
const PACKED_VALID: u32 = 1 << 31;

fn pack(notes: PitchSet, bass: Option<u8>) -> u32 {
    PACKED_VALID
        | u32::from(notes.mask & 0x0FFF)
        | (u32::from(notes.root % 12) << 12)
        | (bass.map_or(0, |bass| u32::from(bass % 12) + 1) << 16)
}

fn unpack(word: u32) -> Option<(PitchSet, Option<u8>)> {
    if word & PACKED_VALID == 0 {
        return None;
    }
    let notes = PitchSet {
        root: ((word >> 12) & 0x0F) as u8,
        mask: (word & 0x0FFF) as u16,
    };
    let bass = ((word >> 16) & 0x1F) as u8;
    Some((notes, bass.checked_sub(1)))
}

/// The wrapper's last report. Written and read on the audio thread, one process call after
/// the other, so relaxed atomics suffice; atomics keep a wrapper that breaks that rule
/// from tearing anything but the values.
#[derive(Debug, Default)]
pub(super) struct TransportContext {
    /// The block fields given for the next block: `TRANSPORT_HAS_*` and `TIMECODE_*`.
    flags: AtomicU32,
    system_time_ns: AtomicU64,
    frames_per_second: AtomicU32,
    smpte_offset_subframes: AtomicI32,
    samples_to_next_clock: AtomicU32,
    /// The chord and scale stay until the host names others, as the native VST3 keeps them.
    chord: AtomicU32,
    scale: AtomicU32,
}

impl TransportContext {
    fn set(&self, context: &NovaTransportContext) {
        self.flags.store(context.flags, Ordering::Relaxed);
        self.system_time_ns
            .store(context.system_time_ns, Ordering::Relaxed);
        self.frames_per_second
            .store(context.frames_per_second, Ordering::Relaxed);
        self.smpte_offset_subframes
            .store(context.smpte_offset_subframes, Ordering::Relaxed);
        self.samples_to_next_clock
            .store(context.samples_to_next_clock, Ordering::Relaxed);
        if context.flags & TRANSPORT_HAS_CHORD != 0 {
            let notes = PitchSet {
                root: context.chord_root,
                mask: context.chord_mask,
            };
            let bass = u8::try_from(context.chord_bass).ok();
            self.chord.store(pack(notes, bass), Ordering::Relaxed);
        }
        if context.flags & TRANSPORT_HAS_SCALE != 0 {
            let notes = PitchSet {
                root: context.scale_root,
                mask: context.scale_mask,
            };
            self.scale.store(pack(notes, None), Ordering::Relaxed);
        }
    }

    /// Adds what the wrapper said to the block's `transport`. The block fields are used
    /// once: a block the wrapper says nothing of has none. `[realtime-safe]`
    pub(super) fn apply(&self, transport: &mut TransportEvent) {
        let flags = self.flags.swap(0, Ordering::Relaxed);
        let has = |flag: u32| flags & flag != 0;
        if has(TRANSPORT_HAS_SYSTEM_TIME) {
            transport.system_time_ns = Some(self.system_time_ns.load(Ordering::Relaxed));
        }
        let frames_per_second = self.frames_per_second.load(Ordering::Relaxed);
        if has(TRANSPORT_HAS_TIMECODE) && frames_per_second > 0 {
            transport.timecode = Some(Timecode {
                frame_rate: FrameRate {
                    frames_per_second,
                    pull_down: has(TIMECODE_PULL_DOWN),
                    drop_frame: has(TIMECODE_DROP_FRAME),
                },
                offset_subframes: self.smpte_offset_subframes.load(Ordering::Relaxed),
            });
        }
        if has(TRANSPORT_HAS_CLOCK) {
            transport.samples_to_next_clock =
                Some(self.samples_to_next_clock.load(Ordering::Relaxed));
        }
        if let Some((notes, bass)) = unpack(self.chord.load(Ordering::Relaxed)) {
            transport.chord = Some(Chord { notes, bass });
        }
        if let Some((notes, _)) = unpack(self.scale.load(Ordering::Relaxed)) {
            transport.scale = Some(notes);
        }
    }

    /// Forgets the chord and scale (a new activation starts from none).
    pub(super) fn clear(&self) {
        self.flags.store(0, Ordering::Relaxed);
        self.chord.store(0, Ordering::Relaxed);
        self.scale.store(0, Ordering::Relaxed);
    }
}

pub(super) static TRANSPORT_CONTEXT: NovaPluginTransportContext = NovaPluginTransportContext {
    set: Some(transport_context_set),
};

unsafe extern "C" fn transport_context_set(
    plugin: *const clap_plugin,
    context: *const NovaTransportContext,
) {
    ffi_unit(|| {
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`); `context` is
        // null or the wrapper's struct for the call.
        let (Some(instance), Some(context)) = (
            unsafe { PluginInstanceState::from_plugin(plugin) },
            unsafe { context.as_ref() },
        ) else {
            return;
        };
        instance.transport_context.set(context);
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context(flags: u32) -> NovaTransportContext {
        NovaTransportContext {
            system_time_ns: 42,
            flags,
            frames_per_second: 30,
            smpte_offset_subframes: -80,
            samples_to_next_clock: 17,
            chord_mask: 0b1001_0001,
            scale_mask: 0b1010_1011_0101,
            chord_root: 2,
            chord_bass: 9,
            scale_root: 7,
            reserved: 0,
        }
    }

    #[test]
    fn block_fields_apply_once_and_chords_stay() {
        let cell = TransportContext::default();
        cell.set(&context(
            TRANSPORT_HAS_SYSTEM_TIME
                | TRANSPORT_HAS_TIMECODE
                | TIMECODE_DROP_FRAME
                | TRANSPORT_HAS_CHORD
                | TRANSPORT_HAS_SCALE
                | TRANSPORT_HAS_CLOCK,
        ));
        let mut first = TransportEvent::default();
        cell.apply(&mut first);
        assert_eq!(first.system_time_ns, Some(42));
        let timecode = first.timecode.unwrap();
        assert_eq!(timecode.frame_rate.frames_per_second, 30);
        assert!(timecode.frame_rate.drop_frame && !timecode.frame_rate.pull_down);
        assert_eq!(timecode.offset_subframes, -80);
        assert_eq!(first.samples_to_next_clock, Some(17));
        let chord = first.chord.unwrap();
        assert_eq!(
            (chord.notes.root, chord.notes.mask, chord.bass),
            (2, 0b1001_0001, Some(9))
        );
        assert_eq!(
            first.scale.map(|scale| (scale.root, scale.mask)),
            Some((7, 0b1010_1011_0101))
        );

        let mut second = TransportEvent::default();
        cell.apply(&mut second);
        assert_eq!(second.system_time_ns, None, "used once");
        assert_eq!(second.timecode, None);
        assert_eq!(second.chord, first.chord, "the chord stays");
        assert_eq!(second.scale, first.scale);

        cell.set(&context(TRANSPORT_HAS_CHORD));
        let mut root_bass = TransportEvent::default();
        let mut plain = context(TRANSPORT_HAS_CHORD);
        plain.chord_bass = -1;
        cell.set(&plain);
        cell.apply(&mut root_bass);
        assert_eq!(root_bass.chord.unwrap().bass, None);

        cell.clear();
        let mut cleared = TransportEvent::default();
        cell.apply(&mut cleared);
        assert_eq!((cleared.chord, cleared.scale), (None, None));
    }
}
