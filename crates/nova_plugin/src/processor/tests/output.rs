//! What the host's output queue takes of a block's events, and what happens to the rest.

use super::bare_shared;
use crate::processor::NovaProcessor;

/// Leaves the audio as it is.
struct Idle;
impl crate::Dsp for Idle {
    type Sample = f32;

    fn new(_: &crate::DspContext, _: &[f32]) -> Self {
        Self
    }
    fn process(&mut self, _: &mut crate::Block<'_>) {}
}

/// A host output queue that takes the first `room` events and refuses the rest.
struct Stingy {
    taken: Vec<&'static str>,
    room: usize,
}

impl nova_plugin_api::OutputEventList for Stingy {
    fn try_push(&mut self, event: nova_plugin_api::OutputEvent<'_>) -> bool {
        use nova_plugin_api::OutputEvent;
        if self.taken.len() == self.room {
            return false;
        }
        self.taken.push(match event {
            OutputEvent::NoteEnd(_) => "note end",
            OutputEvent::ParamGestureBegin(_) => "begin",
            OutputEvent::ParamValue(_) => "value",
            OutputEvent::ParamGestureEnd(_) => "end",
            _ => "other",
        });
        true
    }
}

/// What a host with room for `room` events takes of `stage`d output, and the processor
/// afterwards.
fn sent_to_a_host_with_room(
    processor: &mut NovaProcessor<Idle>,
    room: usize,
    stage: impl FnOnce(&mut crate::plugin_dsp::BlockOutput),
) -> Vec<&'static str> {
    let mut host = Stingy {
        taken: Vec::new(),
        room,
    };
    processor.engine.output.clear();
    stage(&mut processor.engine.output);
    let mut events = nova_plugin_api::OutputEvents::from_list(&mut host);
    // As a process call does: what waits from earlier calls first, then this block's.
    processor.shared.gestures.drain(&mut events);
    processor.send_output(&mut events);
    host.taken
}

#[test]
fn output_events_the_host_refuses_are_counted() {
    let mut processor = NovaProcessor::<Idle>::new(bare_shared(), 48_000.0, 64, None);
    let end = |time| crate::NoteEnd {
        time,
        key: 60,
        channel: 0,
        port: 0,
        note_id: -1,
    };
    let taken = sent_to_a_host_with_room(&mut processor, 1, |output| {
        output.note_ends.extend([end(0), end(1), end(2)]);
    });
    assert_eq!(taken, ["note end"]);
    assert_eq!(processor.drops.pending.refused, 2);
}

#[test]
fn a_gesture_reaches_the_host_whole_or_not_at_all_and_is_never_left_open() {
    use crate::plugin_dsp::ParamOutput;
    let mut processor = NovaProcessor::<Idle>::new(bare_shared(), 48_000.0, 64, None);
    // The gain parameter is writable: the DSP setting it is an edit, with a gesture.
    let edit = |output: &mut crate::plugin_dsp::BlockOutput| {
        output.outputs.push(ParamOutput {
            time: 0,
            index: 0,
            plain: 0.5,
        });
    };
    // No room for the gesture's start: no value without it, and no end.
    assert!(sent_to_a_host_with_room(&mut processor, 0, edit).is_empty());
    // Room for the start and the value only: the end is owed, and goes out first at the
    // next call, before that call's own events.
    assert_eq!(
        sent_to_a_host_with_room(&mut processor, 2, edit),
        ["begin", "value"]
    );
    assert_eq!(
        sent_to_a_host_with_room(&mut processor, 8, edit),
        ["end", "begin", "value", "end"]
    );
    // An end owed when the plugin is deactivated isn't lost with the processor: the
    // next parameter flush sends it, active or not.
    assert_eq!(
        sent_to_a_host_with_room(&mut processor, 2, edit),
        ["begin", "value"]
    );
    let shared = processor.shared.clone();
    drop(processor);
    let mut host = Stingy {
        taken: Vec::new(),
        room: 8,
    };
    crate::processor::flush(
        &shared,
        &mut nova_plugin_api::ParamFlushContext::new(nova_plugin_api::EventLists {
            input: nova_plugin_api::InputEvents::from_slice(&[]),
            output: nova_plugin_api::OutputEvents::from_list(&mut host),
        }),
    );
    assert_eq!(host.taken, ["end"]);
}

#[test]
fn host_channels_a_bus_has_nothing_for_are_silent_except_a_mono_bus_in_stereo() {
    use crate::processor::buffers::write_channels_to;
    use nova_plugin_api::{AudioPortBuffer, AudioProcessBuffer};

    /// What a host port of `host_channels` holds after `bus` is written to it.
    fn written(bus: &[Vec<f32>], host_channels: usize) -> Vec<Vec<f32>> {
        // Stale values, to show which channels were written.
        let mut host = vec![vec![9.0_f32; 4]; host_channels];
        let mut pointers: Vec<*mut f32> = host.iter_mut().map(|c| c.as_mut_ptr()).collect();
        let mut ports = [AudioPortBuffer {
            data32: pointers.as_mut_ptr(),
            data64: std::ptr::null_mut(),
            channel_count: host_channels as u32,
            latency: 0,
            constant_mask: 0,
        }];
        // SAFETY: `host_channels` channels of 4 samples, alive for the call.
        let mut audio =
            unsafe { AudioProcessBuffer::from_raw_buffers(&[], &mut ports, 4) }.unwrap();
        let mut port = audio.port_pair(0);
        let mut channels = port.as_mut().and_then(|port| port.channels().ok());
        assert!(write_channels_to(channels.as_mut(), bus, 0, 4));
        host
    }

    let (left, right, silence) = (vec![0.25; 4], vec![0.5; 4], vec![0.0; 4]);
    // A stereo bus on a 5.1 port: centre, LFE and the surrounds stay empty.
    let surround = written(&[left.clone(), right.clone()], 6);
    assert_eq!(surround[..2], [left.clone(), right]);
    assert!(surround[2..].iter().all(|channel| *channel == silence));
    // A mono bus is heard on both channels of a stereo pair, and only there.
    assert_eq!(
        written(std::slice::from_ref(&left), 2),
        [left.clone(), left.clone()]
    );
    let wide = written(std::slice::from_ref(&left), 6);
    assert_eq!(wide[..2], [left.clone(), left]);
    assert!(wide[2..].iter().all(|channel| *channel == silence));
}
