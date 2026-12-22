//! The block's output to the host: the DSP's note ends, notes, SysEx, MIDI 2.0 packets and
//! parameter values, and the runtime's mapped-controller values and MIDI-CI messages, in
//! time order.

use std::sync::atomic::Ordering;

use nova_plugin_api::{
    HostNote, MidiSysexEvent, OutputEvent, OutputEvents, ParamGestureEvent, ParamValueEvent,
};

use super::NovaProcessor;
use super::host_events::ump_output;
use crate::events::{to_output, to_output_midi2};
use crate::plugin_dsp::{CiItem, Dsp, ParamOutput};

/// Which of the block's output lists an event is in. At equal times events go out in
/// this order, each kind in the order it was queued.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    NoteEnd,
    Note,
    SysEx,
    ParamOutput,
    Ump,
    ControllerValue,
    /// The runtime's MIDI-CI output, last at the block's start.
    MidiCi,
}

/// One output event's place in the send order. Sorting by the fields in this order is
/// the order the host gets them in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Queued {
    time: u32,
    kind: Kind,
    /// Its index in its kind's list.
    index: u32,
}

/// A parameter value as the host takes it.
fn param_value(time: u32, param_id: u32, value: f64) -> OutputEvent<'static> {
    OutputEvent::ParamValue(ParamValueEvent {
        time,
        param_id,
        value,
        note_id: -1,
        port_index: -1,
        channel: -1,
        key: -1,
    })
}

impl<D: Dsp> NovaProcessor<D> {
    /// Sends the block's output to the host in one time-ordered pass. Everything the host
    /// hears of during a block goes through here: CLAP's output queue must not go back in
    /// time (clap-validator refuses it), so nothing is pushed while the events are walked.
    /// An event the host's queue refuses is counted (`Drops::refused`): nothing below
    /// this logs a refusal itself.
    pub(super) fn send_output(&mut self, events: &mut OutputEvents<'_>) {
        let output = &self.engine.output;
        let order = &mut self.send_order;
        order.clear();
        let mut queue = |kind: Kind, times: &mut dyn Iterator<Item = u32>| {
            order.extend(times.enumerate().map(|(index, time)| Queued {
                time,
                kind,
                index: index as u32,
            }));
        };
        queue(Kind::NoteEnd, &mut output.note_ends.iter().map(|e| e.time));
        queue(Kind::Note, &mut output.notes.iter().map(|e| e.time));
        queue(Kind::SysEx, &mut output.sysex.iter().map(|e| e.time));
        queue(
            Kind::ParamOutput,
            &mut output.outputs.iter().map(|e| e.time),
        );
        queue(Kind::Ump, &mut output.ump.iter().map(|e| e.0));
        queue(
            Kind::ControllerValue,
            &mut output.controller_values.iter().map(|e| e.time),
        );
        queue(Kind::MidiCi, &mut output.ci.iter().map(|_| 0));
        order.sort_unstable();

        let host_midi2 = self.shared.host.midi2.load(Ordering::Relaxed);
        let params = self.shared.info.params;
        let mut refused = 0;
        let mut push = |event: OutputEvent<'_>| {
            let taken = events.try_push(event);
            refused += u32::from(!taken);
            taken
        };
        for &Queued { kind, index, .. } in &self.send_order {
            let index = index as usize;
            match kind {
                Kind::NoteEnd => {
                    let end = &output.note_ends[index];
                    push(OutputEvent::NoteEnd(HostNote {
                        time: end.time,
                        note_id: end.note_id,
                        port_index: end.port,
                        channel: end.channel,
                        key: end.key,
                        velocity: 0.0,
                    }));
                }
                // MIDI 2.0 hosts get channel messages as MIDI 2.0, whole.
                Kind::Note if host_midi2 => to_output_midi2(&output.notes[index], |event| {
                    push(event);
                }),
                Kind::Note => to_output(&output.notes[index], |event| {
                    push(event);
                }),
                Kind::ParamOutput => {
                    let ParamOutput {
                        time,
                        index: param,
                        plain,
                    } = output.outputs[index];
                    let spec = &params[param];
                    // A meter set to the value it already shows tells nobody anything;
                    // skipping it keeps a steady meter from flooding the host every block.
                    if spec.readonly && self.shared.params.get_at(param) == plain {
                        continue;
                    }
                    // The store makes the editor see it; the event tells the host.
                    self.shared.params.set_at(param, plain);
                    let value = param_value(time, spec.id, spec.to_host(plain));
                    if spec.readonly {
                        push(value);
                        continue;
                    }
                    // A writable parameter the DSP set is an edit, wrapped in a gesture
                    // that goes out whole or not at all: no value without its start, and
                    // an end the host refuses now is owed to it at the next call.
                    let gesture = ParamGestureEvent {
                        time,
                        param_id: spec.id,
                    };
                    if push(OutputEvent::ParamGestureBegin(gesture)) {
                        push(value);
                        if !push(OutputEvent::ParamGestureEnd(gesture)) {
                            self.shared.gestures.owe_end(param);
                        }
                    }
                }
                Kind::Ump => {
                    let (time, packet) = output.ump[index];
                    if let Some(event) = ump_output(time, packet, host_midi2) {
                        push(event);
                    }
                }
                Kind::MidiCi => match output.ci[index] {
                    CiItem::SysEx { start, len } => {
                        let data = &output.sysex_pool[start as usize..(start + len) as usize];
                        push(OutputEvent::MidiSysex(MidiSysexEvent {
                            time: 0,
                            port_index: 0,
                            data,
                        }));
                    }
                    CiItem::Midi(data) => {
                        push(OutputEvent::Midi(nova_plugin_api::MidiEvent {
                            time: 0,
                            port_index: 0,
                            data,
                        }));
                    }
                    CiItem::Ump(words) => {
                        if let Some(event) = ump_output(0, [words[0], words[1], 0, 0], host_midi2) {
                            push(event);
                        }
                    }
                },
                Kind::SysEx => {
                    let span = output.sysex[index];
                    push(OutputEvent::MidiSysex(MidiSysexEvent {
                        time: span.time,
                        port_index: 0,
                        data: span.bytes(&output.sysex_pool),
                    }));
                }
                Kind::ControllerValue => {
                    let ParamOutput {
                        time,
                        index: param,
                        plain,
                    } = output.controller_values[index];
                    let spec = &params[param];
                    push(param_value(time, spec.id, spec.to_host(plain)));
                }
            }
        }
        self.drops.pending.refused += refused;
    }
}
