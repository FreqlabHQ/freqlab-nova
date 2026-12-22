//! What reaches the processor besides the host's events: the editor's (and the main
//! thread's) messages, binary messages, SysEx and notes, and MIDI-CI from the runtime's
//! responder; and the MIDI state process inquiry reports from.

use nova_plugin_api::InputEvent;

use super::NovaProcessor;
use crate::events::{Event, record_note_state};
use crate::plugin_dsp::Dsp;

impl<D: Dsp> NovaProcessor<D> {
    /// Messages, SysEx and notes from the editor (and the main thread), before the block's
    /// own events: messages in order, then binary messages (requests answered here).
    pub(super) fn take_editor_input(&mut self) {
        while let Some(message) = self.shared.editor.to_dsp.pop() {
            self.engine.dsp.message(message);
        }
        // At least one message a block, and no more than a full payload's worth of
        // bytes, so a burst from the editor is spread over blocks instead of all landing
        // in this one's time budget.
        let mut taken = 0;
        while taken < crate::payload::MAX_PAYLOAD_BYTES {
            let Some(header) = self
                .shared
                .editor
                .to_dsp_bytes
                .pop_into(&mut self.editor.bytes_in)
            else {
                break;
            };
            taken += header.len as usize;
            let dsp = &mut self.engine.dsp;
            let answered = crate::payload::deliver(
                |tag, data, reply| dsp.message_bytes(tag, data, reply),
                header,
                &self.editor.bytes_in,
                &mut self.editor.bytes_answer,
                &self.shared.editor.to_editor_bytes,
            );
            if !answered {
                self.drops.pending.replies += 1;
            }
        }
        let editor = &mut self.editor;
        while editor.sysex_lengths.len() < editor.sysex_lengths.capacity() {
            match self.shared.editor.sysex.pop_into(&mut editor.sysex) {
                Some(0) => self.drops.pending.sysex += 1,
                Some(length) => editor.sysex_lengths.push(length as u32),
                None => break,
            }
        }
        while let Some(note) = self.shared.editor.notes.pop() {
            record_note_state(&self.shared.sources.notes, &note, self.position);
            self.engine.notes.stage(note, None);
        }
    }

    /// MIDI-CI replies and reports the worker queued, into this block's output at its
    /// start, and profile changes to the DSP.
    pub(super) fn send_midi_ci(&mut self) {
        let (Some(ci), Some(shared)) = (self.ci.as_mut(), self.shared.midi.ci.get()) else {
            return;
        };
        let output = &mut self.engine.output;
        let dsp = &mut self.engine.dsp;
        ci.drain(
            shared,
            |item| match item {
                crate::midi_ci::CiOut::SysEx(bytes) => output.push_ci_sysex(bytes),
                crate::midi_ci::CiOut::Midi(crate::midi::state::Reported::Midi1(data)) => {
                    output.push_ci(crate::plugin_dsp::CiItem::Midi(data))
                }
                crate::midi_ci::CiOut::Midi(crate::midi::state::Reported::Ump(words)) => {
                    output.push_ci(crate::plugin_dsp::CiItem::Ump(words))
                }
            },
            |profile, enabled| dsp.midi_ci_profile(profile, enabled),
        );
    }

    /// Feeds one host event to the MIDI state process inquiry reports from: MIDI 2.0
    /// packets as they came, everything else as the MIDI 1.0 it amounts to.
    pub(super) fn feed_midi_state(&mut self, event: &InputEvent<'_>, note: &Event) {
        let Some(ci) = self.ci.as_mut() else {
            return;
        };
        match event {
            InputEvent::Midi2(packet) => ci.state.feed_ump(&packet.data),
            InputEvent::Midi(midi) => ci.state.feed_midi1(midi.data),
            _ => crate::events::to_midi1(note, |data| ci.state.feed_midi1(data)),
        }
    }
}
