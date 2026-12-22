//! The plugin's output events in VST3's terms: notes with IDs, note expressions and poly
//! pressure, MIDI as note and `kLegacyMIDICCOutEvent` events, SysEx, parameter changes
//! and the edits (gestures) the host must hear on the UI thread.

use nova_format_runtime::{MAX_OPEN_GESTURES, OpenGestures};
use nova_plugin_api::{EventBuffer, OutputEvent};
use nova_sync::SpscRing;
use vst3::ComRef;
use vst3::Steinberg::Vst::Event_::EventTypes_::{
    kDataEvent, kLegacyMIDICCOutEvent, kNoteExpressionValueEvent, kNoteOffEvent, kNoteOnEvent,
    kPolyPressureEvent,
};
use vst3::Steinberg::Vst::{
    ControllerNumbers_, DataEvent_, Event, IEventList, IEventListTrait, IParamValueQueue,
    IParamValueQueueTrait, IParameterChanges, IParameterChangesTrait, ProcessData,
};

use super::{BlockState, FIRST_INVENTED_NOTE_ID, Note};
use crate::convert::{expression_out, midi2_to_midi1};
use crate::instance::{Instance, UiEdit};
use crate::params::ParamTable;

impl BlockState {
    /// Hands the plugin's events of the chunk just rendered to the host's output lists.
    ///
    /// # Safety
    ///
    /// `data`'s output lists must be null or the host's for the call.
    pub(super) unsafe fn write_outputs(
        &mut self,
        instance: &Instance,
        output: &EventBuffer,
        data: &mut ProcessData,
    ) {
        // SAFETY: the caller's contract; `from_raw` answers `None` for null.
        let (events, changes) = unsafe {
            (
                ComRef::from_raw(data.outputEvents),
                ComRef::from_raw(data.outputParameterChanges),
            )
        };
        self.write_outputs_to(instance, output, events, changes);
    }

    /// As [`write_outputs`](Self::write_outputs), to the lists there are: with none (a
    /// flush outside `process`) only the edits for the UI thread are taken.
    pub(super) fn write_outputs_to(
        &mut self,
        instance: &Instance,
        output: &EventBuffer,
        events: Option<ComRef<'_, IEventList>>,
        changes: Option<ComRef<'_, IParameterChanges>>,
    ) {
        self.gestures.retry_owed_ends(&instance.edits);
        // The queue of the parameter the last value went to: a plugin writes a
        // parameter's points one after another, so the host is asked once per run.
        let mut queue: Option<(u32, ComRef<'_, IParamValueQueue>)> = None;
        for event in output.iter() {
            match &event {
                OutputEvent::ParamValue(value) => {
                    if let (Some(changes), Some(param)) = (
                        changes.as_ref(),
                        self.params
                            .get(value.param_id & nova_plugin_api::PARAM_ID_MASK),
                    ) {
                        if queue.as_ref().is_none_or(|(id, _)| *id != param.id) {
                            let mut index = 0;
                            // SAFETY: `changes` is the host's live list for this call; it
                            // answers a queue it keeps alive for the call, or null.
                            queue = unsafe {
                                ComRef::from_raw(changes.addParameterData(&param.id, &mut index))
                            }
                            .map(|queue| (param.id, queue));
                        }
                        if let Some((_, queue)) = queue.as_ref() {
                            let mut point = 0;
                            // SAFETY: the host's live queue (above); `point` is a
                            // writable out-parameter.
                            unsafe {
                                queue.addPoint(
                                    self.host_offset(value.time),
                                    param.normalize(value.value).clamp(0.0, 1.0),
                                    &mut point,
                                );
                            }
                        }
                    }
                    self.gestures.queue(&instance.edits, &self.params, &event);
                }
                OutputEvent::ParamGestureBegin(_) | OutputEvent::ParamGestureEnd(_) => {
                    self.gestures.queue(&instance.edits, &self.params, &event);
                }
                _ => {
                    if let Some(events) = events.as_ref() {
                        self.write_event(events, &event);
                    }
                }
            }
        }
        self.gestures.report_dropped();
    }

    /// An event's time as its offset in the host's block: inside the chunk it was
    /// rendered in, whatever the plugin wrote.
    fn host_offset(&self, time: u32) -> i32 {
        (self.output_offset + time.min(self.output_frames.saturating_sub(1))) as i32
    }

    fn bus_for_port(&self, port: i32) -> Option<i32> {
        usize::try_from(port)
            .ok()
            .and_then(|port| self.output_bus_by_port.get(port).copied().flatten())
            .map(|bus| bus as i32)
    }

    fn output_note_id(&self, port: i16, channel: i16, key: i16) -> i32 {
        self.output_notes
            .iter()
            .find(|note| {
                note.used && note.port == port && note.channel == channel && note.key == key
            })
            .map_or(-1, |note| note.note_id)
    }

    fn write_event(&mut self, list: &ComRef<'_, IEventList>, event: &OutputEvent<'_>) {
        // SAFETY: `Event` is plain data (integers, floats and a union of them, with one
        // pointer that may be null): all zeroes is a valid value.
        let mut out: Event = unsafe { std::mem::zeroed() };
        out.sampleOffset = self.host_offset(event.time());
        match event {
            OutputEvent::NoteOn(note) => {
                let Some(bus) = self.bus_for_port(i32::from(note.port_index)) else {
                    return;
                };
                if !(0..=15).contains(&note.channel) || !(0..=127).contains(&note.key) {
                    return;
                }
                let mut note_id = note.note_id;
                let slot = self
                    .output_notes
                    .iter()
                    .position(|n| {
                        n.used
                            && n.port == note.port_index
                            && n.channel == note.channel
                            && n.key == note.key
                    })
                    .or_else(|| self.output_notes.iter().position(|n| !n.used));
                if let Some(slot) = slot {
                    if note_id < 0 {
                        note_id = self.next_note_id;
                        self.next_note_id = if self.next_note_id == i32::MAX {
                            FIRST_INVENTED_NOTE_ID
                        } else {
                            self.next_note_id + 1
                        };
                    }
                    self.output_notes[slot] = Note {
                        used: true,
                        note_id,
                        port: note.port_index,
                        channel: note.channel,
                        key: note.key,
                    };
                }
                out.busIndex = bus;
                out.r#type = kNoteOnEvent as u16;
                out.__field0.noteOn = vst3::Steinberg::Vst::NoteOnEvent {
                    channel: note.channel,
                    pitch: note.key,
                    tuning: 0.0,
                    velocity: note.velocity as f32,
                    length: 0,
                    noteId: note_id,
                };
            }
            OutputEvent::NoteOff(note) => {
                let Some(bus) = self.bus_for_port(i32::from(note.port_index)) else {
                    return;
                };
                if !(0..=15).contains(&note.channel) || !(0..=127).contains(&note.key) {
                    return;
                }
                let mut note_id = note.note_id;
                if let Some(slot) = self.output_notes.iter_mut().find(|n| {
                    n.used
                        && n.port == note.port_index
                        && n.channel == note.channel
                        && n.key == note.key
                        && (note_id < 0 || n.note_id == note_id)
                }) {
                    note_id = slot.note_id;
                    slot.used = false;
                }
                out.busIndex = bus;
                out.r#type = kNoteOffEvent as u16;
                out.__field0.noteOff = vst3::Steinberg::Vst::NoteOffEvent {
                    channel: note.channel,
                    pitch: note.key,
                    velocity: note.velocity as f32,
                    noteId: note_id,
                    tuning: 0.0,
                };
            }
            OutputEvent::NoteEnd(note) | OutputEvent::NoteChoke(note) => {
                for slot in self.active_notes.iter_mut().filter(|slot| {
                    slot.used
                        && slot.port == note.port_index
                        && slot.channel == note.channel
                        && slot.note_id == note.note_id
                }) {
                    slot.used = false;
                }
                return;
            }
            OutputEvent::NoteExpression(expression) => {
                let Some(bus) = self.bus_for_port(i32::from(expression.port_index)) else {
                    return;
                };
                let (mut note_id, mut channel, mut key) =
                    (expression.note_id, expression.channel, expression.key);
                if note_id >= 0 {
                    if let Some(note) = self
                        .output_notes
                        .iter()
                        .find(|n| n.used && n.note_id == note_id && n.port == expression.port_index)
                    {
                        channel = note.channel;
                        key = note.key;
                    }
                } else if (0..=15).contains(&channel) && (0..=127).contains(&key) {
                    note_id = self.output_note_id(expression.port_index, channel, key);
                }
                out.busIndex = bus;
                match expression_out(expression.expression, expression.value) {
                    None => {
                        if !(0..=15).contains(&channel) || !(0..=127).contains(&key) {
                            return;
                        }
                        out.r#type = kPolyPressureEvent as u16;
                        out.__field0.polyPressure = vst3::Steinberg::Vst::PolyPressureEvent {
                            channel,
                            pitch: key,
                            pressure: expression.value.clamp(0.0, 1.0) as f32,
                            noteId: note_id,
                        };
                    }
                    Some((type_id, value)) => {
                        if note_id < 0 {
                            return;
                        }
                        out.r#type = kNoteExpressionValueEvent as u16;
                        out.__field0.noteExpressionValue =
                            vst3::Steinberg::Vst::NoteExpressionValueEvent {
                                typeId: type_id,
                                noteId: note_id,
                                value,
                            };
                    }
                }
            }
            OutputEvent::Midi(midi) => {
                self.write_midi(
                    list,
                    self.host_offset(event.time()),
                    midi.port_index,
                    midi.data,
                );
                return;
            }
            OutputEvent::Midi2(midi) => {
                if let Some(data) = midi2_to_midi1(midi.data) {
                    self.write_midi(list, self.host_offset(event.time()), midi.port_index, data);
                }
                return;
            }
            OutputEvent::MidiSysex(sysex) => {
                if sysex.data.is_empty() {
                    return;
                }
                let Some(bus) = self.bus_for_port(i32::from(sysex.port_index)) else {
                    return;
                };
                out.busIndex = bus;
                out.r#type = kDataEvent as u16;
                // The bytes live in the output buffer's pool until the next `process`
                // call, which is as long as VST3 asks of them.
                out.__field0.data = vst3::Steinberg::Vst::DataEvent {
                    size: sysex.data.len() as u32,
                    r#type: DataEvent_::DataTypes_::kMidiSysEx as u32,
                    bytes: sysex.data.as_ptr(),
                };
            }
            OutputEvent::ParamValue(_)
            | OutputEvent::ParamMod(_)
            | OutputEvent::ParamGestureBegin(_)
            | OutputEvent::ParamGestureEnd(_) => return,
        }
        // SAFETY: `list` is the host's live output list for this call, and `out` a fully
        // initialised event it copies.
        unsafe { list.addEvent(&mut out) };
    }

    /// MIDI 1 out: notes as note events, the rest as `kLegacyMIDICCOutEvent`s.
    fn write_midi(&mut self, list: &ComRef<'_, IEventList>, offset: i32, port: u16, data: [u8; 3]) {
        let Some(bus) = self.bus_for_port(i32::from(port)) else {
            return;
        };
        let status = data[0] & 0xf0;
        let channel = (data[0] & 0x0f) as i16;
        let (d1, d2) = (data[1] & 0x7f, data[2] & 0x7f);
        // SAFETY: as in `write_event`: all zeroes is a valid `Event`.
        let mut out: Event = unsafe { std::mem::zeroed() };
        out.busIndex = bus;
        out.sampleOffset = offset;
        if status == 0x90 && d2 > 0 {
            out.r#type = kNoteOnEvent as u16;
            out.__field0.noteOn = vst3::Steinberg::Vst::NoteOnEvent {
                channel,
                pitch: i16::from(d1),
                tuning: 0.0,
                velocity: f32::from(d2) / 127.0,
                length: 0,
                noteId: -1,
            };
        } else if status == 0x80 || status == 0x90 {
            out.r#type = kNoteOffEvent as u16;
            out.__field0.noteOff = vst3::Steinberg::Vst::NoteOffEvent {
                channel,
                pitch: i16::from(d1),
                velocity: if status == 0x80 {
                    f32::from(d2) / 127.0
                } else {
                    0.0
                },
                noteId: -1,
                tuning: 0.0,
            };
        } else {
            use ControllerNumbers_::*;
            // The SDK's `char8` fields are C `char`: signed on x86_64, unsigned on aarch64
            // Linux. MIDI data bytes are 0..=127, so they fit either way.
            use std::ffi::c_char;
            let (control, value, value2) = match status {
                0xb0 => (d1, d2 as c_char, 0),
                0xc0 => (kCtrlProgramChange as u8, d1 as c_char, 0),
                0xd0 => (kAfterTouch as u8, d1 as c_char, 0),
                0xe0 => (kPitchBend as u8, d1 as c_char, d2 as c_char),
                0xa0 => (kCtrlPolyPressure as u8, d1 as c_char, d2 as c_char),
                // System messages have no VST3 event.
                _ => return,
            };
            out.r#type = kLegacyMIDICCOutEvent as u16;
            out.__field0.midiCCOut = vst3::Steinberg::Vst::LegacyMIDICCOutEvent {
                controlNumber: control,
                channel: channel as c_char,
                value,
                value2,
            };
        }
        // SAFETY: as in `write_event`.
        unsafe { list.addEvent(&mut out) };
    }
}

/// The edits (gestures and the values inside them) the plugin makes, on their way to the
/// host's UI thread.
///
/// The queue to the UI thread can be full: [`OpenGestures`] keeps each gesture's begin
/// and end paired then, and a value is only sent inside a gesture the host heard begin.
pub(super) struct Gestures {
    open: OpenGestures,
    dropped: u32,
}

impl Gestures {
    /// `[non-realtime]`
    pub(super) fn new() -> Self {
        Self {
            open: OpenGestures::with_capacity(MAX_OPEN_GESTURES),
            dropped: 0,
        }
    }

    /// Whether the plugin has a gesture open on `id`: the host's own values for it wait.
    pub(super) fn is_open(&self, id: u32) -> bool {
        self.open.is_open(id)
    }

    /// The gestures the host heard begin and has not heard end.
    pub(super) fn unfinished(&self) -> impl Iterator<Item = u32> + '_ {
        self.open.unfinished()
    }

    /// Takes the unfinished gestures out, leaving none open or owed.
    pub(super) fn take_unfinished(&mut self) -> impl Iterator<Item = u32> + '_ {
        self.open.take_unfinished()
    }

    /// Sends the ends that found the queue full. `[realtime-safe]`
    pub(super) fn retry_owed_ends(&mut self, edits: &SpscRing<UiEdit>) {
        self.open.retry_owed_ends(|id| edits.push(UiEdit::End(id)));
    }

    /// Queues one of the plugin's edits for the host. `[realtime-safe]`
    pub(super) fn queue(
        &mut self,
        edits: &SpscRing<UiEdit>,
        table: &ParamTable,
        event: &OutputEvent<'_>,
    ) {
        let id_of = |plugin_id: u32| {
            table
                .get(plugin_id & nova_plugin_api::PARAM_ID_MASK)
                .map(|param| param.id)
        };
        match event {
            OutputEvent::ParamGestureBegin(gesture) => {
                if let Some(id) = id_of(gesture.param_id) {
                    self.begin(edits, id);
                }
            }
            OutputEvent::ParamGestureEnd(gesture) => {
                if let Some(id) = id_of(gesture.param_id) {
                    self.end(edits, id);
                }
            }
            OutputEvent::ParamValue(value) => {
                if let Some(id) = id_of(value.param_id) {
                    self.value(edits, id, value.value);
                }
            }
            _ => {}
        }
    }

    fn begin(&mut self, edits: &SpscRing<UiEdit>, id: u32) {
        if !self.open.begin(id, || edits.push(UiEdit::Begin(id))) {
            self.dropped += 1;
        }
    }

    fn end(&mut self, edits: &SpscRing<UiEdit>, id: u32) {
        self.open.end(id, || edits.push(UiEdit::End(id)));
    }

    fn value(&mut self, edits: &SpscRing<UiEdit>, id: u32, plain: f64) {
        if self.is_open(id) && !edits.push(UiEdit::Value(id, plain)) {
            self.dropped += 1;
        }
    }

    /// Says once how many edits the full queue cost since the last report.
    /// `[realtime-safe]`
    pub(super) fn report_dropped(&mut self) {
        if self.dropped > 0 {
            nova_log::rtwarn!(
                "vst3: {} of the plugin's edits didn't reach the host (its queue was full)",
                self.dropped
            );
            self.dropped = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drain(edits: &SpscRing<UiEdit>) -> Vec<UiEdit> {
        std::iter::from_fn(|| edits.pop()).collect()
    }

    #[test]
    fn a_gesture_and_the_value_inside_it_reach_the_queue_in_order() {
        let edits = SpscRing::new(8);
        let mut gestures = Gestures::new();
        gestures.begin(&edits, 7);
        assert!(gestures.is_open(7));
        gestures.value(&edits, 7, 0.25);
        gestures.end(&edits, 7);
        assert_eq!(
            drain(&edits),
            [UiEdit::Begin(7), UiEdit::Value(7, 0.25), UiEdit::End(7)]
        );
        assert_eq!(gestures.unfinished().count(), 0);
        assert_eq!(gestures.dropped, 0);
    }

    #[test]
    fn a_value_outside_a_gesture_is_not_an_edit() {
        let edits = SpscRing::new(8);
        let mut gestures = Gestures::new();
        gestures.value(&edits, 7, 0.25);
        assert_eq!(drain(&edits), []);
        assert_eq!(gestures.dropped, 0);
    }

    #[test]
    fn a_begin_the_queue_has_no_room_for_takes_its_values_and_end_with_it() {
        let edits = SpscRing::new(1);
        let mut gestures = Gestures::new();
        gestures.begin(&edits, 1);
        gestures.begin(&edits, 2);
        gestures.value(&edits, 2, 0.5);
        gestures.end(&edits, 2);
        assert!(!gestures.is_open(2), "a gesture the host never heard begin");
        assert_eq!(drain(&edits), [UiEdit::Begin(1)]);
        assert_eq!(gestures.unfinished().collect::<Vec<_>>(), [1]);
        assert_eq!(gestures.dropped, 1, "the begin; its value was never tried");
    }

    #[test]
    fn an_end_the_queue_has_no_room_for_is_sent_with_a_later_block() {
        let edits = SpscRing::new(1);
        let mut gestures = Gestures::new();
        gestures.begin(&edits, 7);
        gestures.end(&edits, 7);
        assert!(!gestures.is_open(7), "the plugin's gesture is over");
        assert_eq!(
            gestures.unfinished().collect::<Vec<_>>(),
            [7],
            "but the host is still owed its end"
        );
        assert_eq!(drain(&edits), [UiEdit::Begin(7)]);
        gestures.retry_owed_ends(&edits);
        assert_eq!(drain(&edits), [UiEdit::End(7)]);
        assert_eq!(gestures.unfinished().count(), 0);
    }
}
