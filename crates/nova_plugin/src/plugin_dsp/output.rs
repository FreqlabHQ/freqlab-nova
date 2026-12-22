//! What a block sends back to the host: [`BlockOutput`], the fixed-capacity lists
//! [`Block`]'s send methods fill and the processor drains after each host block.

use super::block::SysExSpan;
// Named by the docs below.
#[cfg(doc)]
use super::{Block, Dsp};
use crate::events::Event;

/// A parameter value on its way to the host.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ParamOutput {
    /// Sample offset within the host's block.
    pub(crate) time: u32,
    pub(crate) index: usize,
    pub(crate) plain: f64,
}

/// Tells the host a voice has finished (CLAP `NOTE_END`), for hosts that track voices.
/// The key, channel, port and note ID are the note's own, from its
/// [`EventKind::NoteOn`](crate::EventKind::NoteOn); [`VoiceId::note_end`](crate::VoiceId::note_end)
/// builds one.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NoteEnd {
    /// Sample offset within the block.
    pub time: u32,
    /// The note's key, 0..=127.
    pub key: i16,
    /// The note's MIDI channel, 0..=15.
    pub channel: i16,
    /// The note port the note arrived on.
    pub port: i16,
    /// The host's note ID, or -1 when it gave none.
    pub note_id: i32,
}

/// The default [`Dsp::EVENT_CAPACITY`]: note and MIDI events a plugin may send per host
/// block, and receive per segment.
pub const DEFAULT_EVENT_CAPACITY: usize = 1024;
/// Bytes of SysEx a plugin may send, and receive, per host block.
pub const SYSEX_POOL_BYTES: usize = 64 * 1024;

/// Everything the DSP sends back to the host in one host block. Fixed capacity; pushes
/// beyond it are refused (and counted), never allocated.
pub(crate) struct BlockOutput {
    pub(crate) note_ends: Vec<NoteEnd>,
    pub(crate) notes: Vec<Event>,
    pub(crate) sysex: Vec<SysExSpan>,
    pub(crate) sysex_pool: Vec<u8>,
    /// MIDI 2.0 packets: `(time, words)`.
    pub(crate) ump: Vec<(u32, [u32; 4])>,
    /// Parameter values the DSP set ([`Block::set_output`], [`Block::set_param`]).
    pub(crate) outputs: Vec<ParamOutput>,
    /// Parameters the runtime set from mapped MIDI controllers (`[[midi_map]]`, learned
    /// ones), sent as plain values (no gesture), like a host's own MIDI learn.
    pub(crate) controller_values: Vec<ParamOutput>,
    /// MIDI-CI replies and reports from the runtime (not the DSP), at the block's start,
    /// sent after the DSP's own events there and in this order.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) ci: Vec<CiItem>,
    /// MIDI-CI properties the DSP said changed ([`Block::notify_midi_ci_property`]), one
    /// bit each.
    pub(crate) ci_notify: u64,
    /// Events an output list holds when the plugin has use for it (`Dsp::EVENT_CAPACITY`);
    /// each list refuses pushes past its own allocation ([`BlockOutput::for_plugin`]).
    #[cfg(not(target_family = "wasm"))]
    pub(crate) capacity: usize,
    /// The DSP asked for a restart ([`Block::request_restart`]).
    pub(crate) restart: bool,
    /// Transport requests to the host ([`Block::request_transport`]), in order.
    pub(crate) transport: [Option<crate::TransportRequest>; MAX_TRANSPORT_REQUESTS],
    /// Added to event times: the segment's offset in the host block.
    pub(crate) offset: u32,
    pub(crate) dropped: u32,
}

/// Which of [`BlockOutput`]'s lists get room.
struct OutputSizes {
    note_ends: bool,
    notes: bool,
    sysex: bool,
    #[cfg(not(target_family = "wasm"))]
    midi_ci: bool,
    controller_values: bool,
    capacity: usize,
}

/// A push would make the list reallocate: refuse it instead (the lists never grow on the
/// audio thread).
#[inline]
pub(super) fn is_full<T>(list: &Vec<T>) -> bool {
    list.len() >= list.capacity()
}

/// Whether the plugin takes notes: a note input, an instrument, or per-voice modulation.
#[cfg(not(target_family = "wasm"))]
pub(crate) fn takes_notes(info: &crate::PluginInfo) -> bool {
    info.midi_input || info.is_instrument() || info.params.iter().any(|spec| spec.polyphonic)
}

/// Most transport requests the DSP may make per host block.
pub(crate) const MAX_TRANSPORT_REQUESTS: usize = 8;

/// Most MIDI-CI messages (SysEx and report MIDI) the runtime sends per host block.
#[cfg(not(target_family = "wasm"))]
pub(crate) const MAX_CI_EVENTS: usize = 1024;

/// One MIDI-CI output event: SysEx in the block's SysEx pool, or report MIDI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg(not(target_family = "wasm"))]
pub(crate) enum CiItem {
    SysEx { start: u32, len: u32 },
    Midi([u8; 3]),
    Ump([u32; 2]),
}

impl BlockOutput {
    /// Adds a MIDI-CI SysEx message at the block's start; false when there's no room (it
    /// waits for the next block).
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn push_ci_sysex(&mut self, data: &[u8]) -> bool {
        if is_full(&self.ci) || self.sysex_pool.len() + data.len() > self.sysex_pool.capacity() {
            return false;
        }
        let start = self.sysex_pool.len() as u32;
        self.sysex_pool.extend_from_slice(data);
        self.ci.push(CiItem::SysEx {
            start,
            len: data.len() as u32,
        });
        true
    }

    /// Adds a parameter value the runtime set from a mapped MIDI controller at `time` in
    /// the host's block, for the host to hear of in time order with the DSP's events. Only
    /// the plugin processor maps controllers; the web build has no MIDI map.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn push_controller_value(&mut self, time: u32, index: usize, plain: f64) {
        if is_full(&self.controller_values) {
            self.dropped += 1;
            return;
        }
        self.controller_values
            .push(ParamOutput { time, index, plain });
    }

    /// Adds a MIDI-CI report message at the block's start; false when there's no room.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn push_ci(&mut self, item: CiItem) -> bool {
        if is_full(&self.ci) {
            return false;
        }
        self.ci.push(item);
        true
    }

    /// Room for `capacity` events of each kind (at least 64).
    pub(crate) fn with_capacity(capacity: usize) -> Self {
        Self::sized(OutputSizes {
            note_ends: true,
            notes: true,
            sysex: true,
            #[cfg(not(target_family = "wasm"))]
            midi_ci: true,
            controller_values: true,
            capacity,
        })
    }

    /// Room only for what the plugin can send: note ends when it takes notes, notes and
    /// MIDI with a note output, SysEx with a note output or MIDI-CI, MIDI-CI's messages
    /// with MIDI-CI, and controller values when it maps controllers to parameters. A list
    /// it has no use for holds nothing (a push is refused and counted).
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn for_plugin(info: &crate::PluginInfo, capacity: usize, midi_ci: bool) -> Self {
        Self::sized(OutputSizes {
            note_ends: takes_notes(info),
            notes: info.midi_output,
            sysex: info.midi_output || midi_ci,
            midi_ci,
            controller_values: info.midi_learn || !info.midi_map.is_empty(),
            capacity,
        })
    }

    /// Events the lists can hold together (for sorting them into one send order).
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn total_capacity(&self) -> usize {
        self.note_ends.capacity()
            + self.notes.capacity()
            + self.sysex.capacity()
            + self.ump.capacity()
            + self.outputs.capacity()
            + self.controller_values.capacity()
            + self.ci.capacity()
    }

    fn sized(sizes: OutputSizes) -> Self {
        let capacity = sizes.capacity.max(64);
        let size = |used: bool| if used { capacity } else { 0 };
        Self {
            #[cfg(not(target_family = "wasm"))]
            capacity,
            note_ends: Vec::with_capacity(size(sizes.note_ends)),
            notes: Vec::with_capacity(size(sizes.notes)),
            sysex: Vec::with_capacity(size(sizes.sysex)),
            sysex_pool: Vec::with_capacity(if sizes.sysex { SYSEX_POOL_BYTES } else { 0 }),
            ump: Vec::with_capacity(size(sizes.notes)),
            outputs: Vec::with_capacity(capacity),
            controller_values: Vec::with_capacity(size(sizes.controller_values)),
            #[cfg(not(target_family = "wasm"))]
            ci: Vec::with_capacity(if sizes.midi_ci { MAX_CI_EVENTS } else { 0 }),
            ci_notify: 0,
            restart: false,
            transport: [None; MAX_TRANSPORT_REQUESTS],
            offset: 0,
            dropped: 0,
        }
    }

    pub(crate) fn clear(&mut self) {
        self.note_ends.clear();
        self.notes.clear();
        self.sysex.clear();
        self.sysex_pool.clear();
        self.ump.clear();
        self.outputs.clear();
        self.controller_values.clear();
        #[cfg(not(target_family = "wasm"))]
        self.ci.clear();
        self.ci_notify = 0;
        self.restart = false;
        self.transport = [None; MAX_TRANSPORT_REQUESTS];
        self.offset = 0;
        self.dropped = 0;
    }
}
