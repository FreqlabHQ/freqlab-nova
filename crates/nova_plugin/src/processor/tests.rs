use super::ump_output;
use crate::engine::buffers::DryDelay;

mod drops;
mod midi2;
mod output;
mod precision;

#[test]
fn dry_delay_shifts_by_the_latency() {
    let mut delay = DryDelay::<f32>::new(1, 3);
    let mut buffers = vec![vec![1.0, 2.0, 3.0, 4.0, 5.0]];
    delay.process(&mut buffers, 5);
    assert_eq!(buffers[0], vec![0.0, 0.0, 0.0, 1.0, 2.0]);
    let mut next = vec![vec![6.0, 7.0]];
    delay.process(&mut next, 2);
    assert_eq!(next[0], vec![3.0, 4.0]);
}

#[test]
fn dry_delay_matches_a_per_sample_delay_across_wraps() {
    // Block sizes that straddle the ring's end in every way.
    let mut delay = DryDelay::<f32>::new(1, 7);
    let input: Vec<f32> = (1..=200).map(|n| n as f32).collect();
    let mut output = Vec::new();
    let mut at = 0;
    for size in [1, 6, 7, 8, 13, 3, 50, 2, 64, 46].into_iter().cycle() {
        if at >= input.len() {
            break;
        }
        let end = (at + size).min(input.len());
        let mut block = vec![input[at..end].to_vec()];
        delay.process(&mut block, end - at);
        output.extend_from_slice(&block[0]);
        at = end;
    }
    let expected: Vec<f32> = (0..200)
        .map(|n| if n < 7 { 0.0 } else { (n - 6) as f32 })
        .collect();
    assert_eq!(output, expected);
}

#[test]
fn zero_latency_passes_through() {
    let mut delay = DryDelay::<f32>::new(2, 0);
    let mut buffers = vec![vec![1.0, 2.0], vec![3.0, 4.0]];
    delay.process(&mut buffers, 2);
    assert_eq!(buffers, vec![vec![1.0, 2.0], vec![3.0, 4.0]]);
}

#[test]
fn ump_goes_out_as_midi2_or_as_the_midi1_it_amounts_to() {
    use nova_plugin_api::OutputEvent;
    let note_on = crate::midi::ump::midi1_to_midi2(0, [0x91, 60, 100]).unwrap();
    let packet = [note_on[0], note_on[1], 0, 0];
    assert!(matches!(
        ump_output(5, packet, true),
        Some(OutputEvent::Midi2(event)) if event.time == 5 && event.data == packet
    ));
    assert!(matches!(
        ump_output(5, packet, false),
        Some(OutputEvent::Midi(event)) if event.data == [0x91, 60, 100]
    ));
    // MIDI 1.0 in UMP.
    let word = crate::midi::ump::midi1_to_ump(0, [0xb0, 7, 90]).unwrap();
    assert!(matches!(
        ump_output(0, [word, 0, 0, 0], false),
        Some(OutputEvent::Midi(event)) if event.data == [0xb0, 7, 90]
    ));
    // Per-note pitch bend has no MIDI 1.0 message: dropped.
    assert!(ump_output(0, [0x4060_3c00, 0x8000_0000, 0, 0], false).is_none());
}

#[test]
fn host_transport_fields_reach_the_dsp() {
    use nova_plugin_api::{TransportEvent, TransportFlags};
    let event = TransportEvent {
        time: 0,
        flags: TransportFlags::all(),
        tempo: 128.0,
        tempo_inc: 0.001,
        song_position_beats: 13.5,
        song_position_seconds: 6.3,
        loop_start_beats: 8.0,
        loop_end_beats: 16.0,
        loop_start_seconds: 3.75,
        loop_end_seconds: 7.5,
        bar_start_beats: 12.0,
        bar_number: 3,
        tsig_num: 7,
        tsig_denom: 8,
        steady_time: Some(4096),
        system_time_ns: Some(77),
        timecode: Some(nova_plugin_api::Timecode {
            frame_rate: nova_plugin_api::FrameRate {
                frames_per_second: 25,
                pull_down: false,
                drop_frame: false,
            },
            offset_subframes: 0,
        }),
        chord: Some(nova_plugin_api::Chord {
            notes: nova_plugin_api::PitchSet {
                root: 9,
                mask: 0b1000_1001,
            },
            bass: None,
        }),
        scale: Some(nova_plugin_api::PitchSet {
            root: 0,
            mask: 0b1010_1011_0101,
        }),
        samples_to_next_clock: Some(12),
    };
    let transport = super::transport_from(event);
    assert_eq!(transport.steady_time, Some(4096));
    assert_eq!(transport.system_time_ns, Some(77));
    assert_eq!(transport.chord.unwrap().notes.root, 9);
    assert_eq!(transport.scale.unwrap().mask, 0b1010_1011_0101);
    assert_eq!(transport.samples_to_next_clock, Some(12));
    // 6.3 s at 25 fps: 00:00:06:07.
    assert_eq!(transport.smpte(), Some((0, 0, 6, 7)));
    assert!(transport.playing && transport.recording && transport.pre_roll);
    // Each flag on its own means only itself.
    let only = |flags| super::transport_from(TransportEvent { flags, ..event });
    let recording = only(TransportFlags::IS_RECORDING);
    assert!(recording.recording && !recording.pre_roll);
    let pre_roll = only(TransportFlags::IS_WITHIN_PRE_ROLL);
    assert!(pre_roll.pre_roll && !pre_roll.recording);
    assert_eq!(transport.tempo, Some(128.0));
    assert_eq!(transport.position_beats, Some(13.5));
    assert_eq!(transport.position_seconds, Some(6.3));
    assert_eq!(transport.time_signature, Some((7, 8)));
    assert_eq!(
        (transport.bar_start_beats, transport.bar_number),
        (Some(12.0), Some(3))
    );
    assert_eq!(transport.loop_beats, Some((8.0, 16.0)));
    assert_eq!(transport.loop_seconds, Some((3.75, 7.5)));
    assert_eq!(transport.tempo_increment, 0.001);
    // Without the flags, nothing is claimed.
    let bare = super::transport_from(TransportEvent {
        flags: TransportFlags::empty(),
        ..event
    });
    assert!(!bare.playing && bare.tempo.is_none() && bare.time_signature.is_none());
    assert!(bare.loop_beats.is_none() && bare.bar_number.is_none());
}

#[test]
fn editor_sysex_lands_at_the_start_of_the_block() {
    let bytes = [0xf0, 1, 2, 0xf7, 0xf0, 3, 0xf7];
    use crate::engine::SysExStaging;
    use crate::plugin_dsp::SysExSpan;
    let span = |time, start, len| SysExSpan { time, start, len };
    let mut staging = SysExStaging::new(true);
    // A host message already in the pool stays first.
    assert!(staging.queue(5, &[0xf0, 9, 0xf7]));
    let dropped = nova_alloc_check::assert_no_alloc(|| staging.queue_carried(&bytes, &[4, 3]));
    assert_eq!(dropped, 0);
    assert_eq!(
        staging.events,
        vec![span(5, 0, 3), span(0, 3, 4), span(0, 7, 3)]
    );
    assert_eq!(&staging.pool[3..], &bytes);
    // No room in the event list: counted, not added.
    while staging.queue(0, &[]) {}
    assert_eq!(staging.events.len(), super::MAX_SYSEX_EVENTS);
    assert_eq!(staging.queue_carried(&bytes, &[4, 3]), 2);
    assert_eq!(staging.pool.len(), 10);
}

#[test]
fn every_task_result_reaches_the_dsp_through_the_worker() {
    use std::sync::Arc;
    use std::sync::atomic::Ordering;

    use crate::{Block, Data, Dsp, DspContext, Message};

    static SEEN: std::sync::Mutex<Vec<f32>> = std::sync::Mutex::new(Vec::new());
    struct NoHost;
    impl nova_plugin_api::HostParams for NoHost {
        fn request_flush(&self) {}
    }
    impl nova_plugin_api::HostState for NoHost {
        fn mark_dirty(&self) {}
    }
    impl nova_plugin_api::HostLifecycle for NoHost {
        fn request_restart(&self) {}
        fn request_process(&self) {}
        fn request_callback(&self) {}
    }
    struct Tasks;
    impl Dsp for Tasks {
        type Sample = f32;

        fn new(_: &DspContext, _: &[f32]) -> Self {
            Tasks
        }
        fn process(&mut self, _: &mut Block<'_>) {}
        fn receive_data(&mut self, data: Data) -> Option<Data> {
            if let Some(value) = data.get::<f32>() {
                SEEN.lock().unwrap().push(*value);
            }
            Some(data)
        }
    }

    let shared = crate::shared::Shared::new(
        &crate::offline::tests::INFO,
        crate::shared::HostHandles {
            params: Arc::new(NoHost),
            state: Arc::new(NoHost),
            lifecycle: Arc::new(NoHost),
            gui: None,
            audio_ports: None,
            note_ports: None,
            #[cfg(any(feature = "editor", feature = "native-editor"))]
            fault: Arc::default(),
        },
        crate::shared::PluginConstants {
            run_task: |task: Message, _| Some(Data::new(task.values[0])),
            ..crate::shared::PluginConstants::inert()
        },
    );
    shared
        .active
        .sample_rate
        .store(48_000.0_f64.to_bits(), Ordering::Release);
    let mut processor = super::NovaProcessor::<Tasks>::new(shared.clone(), 48_000.0, 64, None);
    // Two tasks queued in one block (`Block::spawn_task` twice), before the worker wakes:
    // both results arrive, in order.
    assert!(shared.pipeline.tasks.push(Message::new(0, &[1.0])));
    assert!(shared.pipeline.tasks.push(Message::new(0, &[2.0])));
    shared.pipeline.worker.note_task();
    shared.start_worker();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while SEEN.lock().unwrap().len() < 2 && std::time::Instant::now() < deadline {
        shared
            .pipeline
            .deliver(&mut processor.engine.dsp, &mut processor.retiring);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(*SEEN.lock().unwrap(), [1.0, 2.0]);
    drop(processor);
    shared.pipeline.worker.stop();
}

#[test]
fn a_note_end_past_the_block_lands_on_its_last_sample() {
    use crate::offline::OfflineRunner;
    use crate::{Block, Dsp, DspContext};

    struct LateEnd;
    impl Dsp for LateEnd {
        type Sample = f32;

        fn new(_: &DspContext, _: &[f32]) -> Self {
            LateEnd
        }
        fn process(&mut self, block: &mut Block<'_>) {
            block.end_note(crate::NoteEnd {
                time: 10_000,
                key: 60,
                channel: 0,
                port: 0,
                note_id: -1,
            });
        }
    }

    let mut runner = OfflineRunner::<LateEnd>::new(&crate::offline::tests::INFO, 48_000.0, 64, 1);
    let mut block = vec![vec![0.0; 64]];
    runner.process_block(&mut block, &[]);
    assert_eq!(runner.sent_note_ends().len(), 1);
    assert_eq!(runner.sent_note_ends()[0].time, 63);
}

/// A Shared with no host, for tests that drive the processor's pieces directly.
fn bare_shared() -> std::sync::Arc<crate::shared::Shared> {
    shared_for(&crate::offline::tests::INFO)
}

fn shared_for(info: &'static crate::PluginInfo) -> std::sync::Arc<crate::shared::Shared> {
    use std::sync::Arc;
    struct NoHost;
    impl nova_plugin_api::HostParams for NoHost {
        fn request_flush(&self) {}
    }
    impl nova_plugin_api::HostState for NoHost {
        fn mark_dirty(&self) {}
    }
    impl nova_plugin_api::HostLifecycle for NoHost {
        fn request_restart(&self) {}
        fn request_process(&self) {}
        fn request_callback(&self) {}
    }
    crate::shared::Shared::bare(info, Arc::new(NoHost), Arc::new(NoHost), Arc::new(NoHost))
}

#[test]
fn editor_requests_are_answered_at_the_start_of_a_block_without_allocating() {
    use crate::{Block, Dsp, DspContext, Reply};

    /// Answers a request with its payload reversed; counts plain binary messages.
    struct Echo {
        plain: u32,
    }
    impl Dsp for Echo {
        type Sample = f32;

        fn new(_: &DspContext, _: &[f32]) -> Self {
            Echo { plain: 0 }
        }
        fn process(&mut self, _: &mut Block<'_>) {}
        fn message_bytes(&mut self, tag: u32, data: &[u8], reply: &mut Reply<'_>) {
            if reply.is_request() {
                for byte in data.iter().rev() {
                    reply.write(&[*byte]);
                }
                reply.write(&tag.to_le_bytes());
            } else {
                self.plain += 1;
            }
        }
    }

    let shared = bare_shared();
    let mut processor = super::NovaProcessor::<Echo>::new(shared.clone(), 48_000.0, 64, None);
    // What `nova.message.sendBytes` queues: a plain message, then a request (id 7), then a
    // 64 KiB request (the editor's first update allocates the queues).
    shared.editor.to_dsp_bytes.ensure();
    shared.editor.to_editor_bytes.ensure();
    assert!(shared.editor.to_dsp_bytes.push(1, 0, &[9; 100]));
    assert!(shared.editor.to_dsp_bytes.push(2, 7, &[1, 2, 3]));
    let big = vec![5; crate::MAX_PAYLOAD_BYTES - 4];
    assert!(shared.editor.to_dsp_bytes.push(3, 8, &big));
    nova_alloc_check::assert_no_alloc(|| processor.take_editor_input());
    let mut out = Vec::with_capacity(crate::MAX_PAYLOAD_BYTES);
    let header = shared.editor.to_editor_bytes.pop_into(&mut out).unwrap();
    assert_eq!(
        (header.tag, header.id),
        (2, 7),
        "the answer carries the request's id"
    );
    assert_eq!(out, [3, 2, 1, 2, 0, 0, 0]);
    let header = shared.editor.to_editor_bytes.pop_into(&mut out).unwrap();
    assert_eq!(
        (header.tag, header.id, out.len()),
        (3, 8, crate::MAX_PAYLOAD_BYTES)
    );
    assert!(
        shared.editor.to_editor_bytes.pop_into(&mut out).is_none(),
        "no answer to a plain message"
    );
    assert_eq!(processor.engine.dsp.as_static().plain, 1);
    // A burst is spread over blocks: once a full payload's worth has been handed over,
    // the rest waits for the next block.
    let full = vec![5; crate::MAX_PAYLOAD_BYTES];
    assert!(shared.editor.to_dsp_bytes.push(4, 0, &full));
    assert!(shared.editor.to_dsp_bytes.push(5, 9, &[1]));
    processor.take_editor_input();
    assert!(shared.editor.to_editor_bytes.pop_into(&mut out).is_none());
    processor.take_editor_input();
    assert_eq!(
        shared.editor.to_editor_bytes.pop_into(&mut out).unwrap().id,
        9
    );
}

#[test]
fn the_main_thread_side_gets_dsp_messages_then_idles_and_reaches_dsp_and_editor() {
    use crate::{MainContext, MainThread, Message};
    use std::sync::{Arc, Mutex};

    /// The messages seen, and the idle calls.
    #[derive(Default)]
    struct Main(Arc<Mutex<(Vec<u32>, u32)>>);
    impl MainThread for Main {
        fn idle(&mut self, context: &mut MainContext<'_>) {
            self.0.lock().unwrap().1 += 1;
            assert_eq!(context.sample_rate(), None, "inactive");
            assert_eq!(context.plugin_format(), crate::PluginFormat::Clap);
            assert!(context.send_to_dsp(Message::new(10, &[context.param(0) as f32])));
            assert!(context.send_to_editor(Message::new(11, &[])));
        }
        fn message(&mut self, message: Message, _: &mut MainContext<'_>) {
            let mut seen = self.0.lock().unwrap();
            assert_eq!(seen.1, 0, "messages come before idle");
            seen.0.push(message.tag);
        }
    }

    let shared = bare_shared();
    // What `Block::send_to_main` queues.
    assert!(shared.main_thread.from_dsp.push(Message::new(1, &[])));
    assert!(shared.main_thread.from_dsp.push(Message::new(2, &[])));
    let seen = Arc::new(Mutex::new((Vec::new(), 0)));
    *shared.main_thread.plugin.lock() = Some(Box::new(Main(seen.clone())));
    shared.run_main_thread();
    assert_eq!(*seen.lock().unwrap(), (vec![1, 2], 1));
    let to_dsp = shared.editor.to_dsp.pop().unwrap();
    assert_eq!(to_dsp.tag, 10);
    assert_eq!(to_dsp.values[0], shared.params.get_at(0) as f32);
    assert_eq!(shared.editor.from_main.lock().pop_front().unwrap().tag, 11);
}

#[test]
fn the_host_automation_mode_reaches_the_main_thread() {
    use nova_plugin_api::{HostAutomationState, PluginAutomationStateExtension};
    use std::sync::{Arc, Mutex};

    /// Records what `idle` sees.
    struct Seen(Arc<Mutex<Vec<crate::HostAutomation>>>);
    impl crate::MainThread for Seen {
        fn idle(&mut self, context: &mut crate::MainContext<'_>) {
            self.0.lock().unwrap().push(context.host_automation());
        }
    }

    let shared = bare_shared();
    let seen = Arc::new(Mutex::new(Vec::new()));
    *shared.main_thread.plugin.lock() = Some(Box::new(Seen(seen.clone())));
    // Off until a host says otherwise (AU never does).
    shared.run_main_thread();
    let extension = crate::shared::HostAutomationExtension(shared.clone());
    extension.set_automation_state(HostAutomationState {
        read: true,
        write: false,
    });
    shared.run_main_thread();
    extension.set_automation_state(HostAutomationState {
        read: true,
        write: true,
    });
    shared.run_main_thread();
    extension.set_automation_state(HostAutomationState::default());
    shared.run_main_thread();
    let off = crate::HostAutomation::default();
    let read = crate::HostAutomation {
        read: true,
        write: false,
    };
    let both = crate::HostAutomation {
        read: true,
        write: true,
    };
    assert_eq!(*seen.lock().unwrap(), [off, read, both, off]);
}

#[test]
fn clap_automation_states_add_up_to_the_host_automation_mode() {
    use nova_plugin_api::{ParamAutomation, PluginParamIndicationExtension};

    use nova_params::{ParamKind, ParamSpec};

    static PARAMS: [ParamSpec; 2] = [
        ParamSpec::new("gain", ParamKind::Float, 0.0, 1.0, 0.5),
        ParamSpec::new("pan", ParamKind::Float, 0.0, 1.0, 0.5),
    ];
    static INFO: crate::PluginInfo = crate::PluginInfo {
        params: &PARAMS,
        ..crate::offline::tests::INFO
    };
    let shared = shared_for(&INFO);
    let id = |index: usize| PARAMS[index].id;
    let indication = crate::shared::ParamIndicationExtension(shared.clone());
    let mode = |read, write| crate::HostAutomation { read, write };
    assert_eq!(shared.host.automation(), mode(false, false));

    indication.set_automation(id(0), ParamAutomation::Present, None);
    assert_eq!(shared.host.automation(), mode(false, false));
    indication.set_automation(id(0), ParamAutomation::Playing, None);
    assert_eq!(shared.host.automation(), mode(true, false));
    indication.set_automation(id(1), ParamAutomation::Recording, None);
    assert_eq!(shared.host.automation(), mode(true, true));
    indication.set_automation(id(0), ParamAutomation::Overriding, None);
    assert_eq!(shared.host.automation(), mode(true, true));
    indication.set_automation(id(0), ParamAutomation::None, None);
    assert_eq!(shared.host.automation(), mode(false, true));
    indication.set_automation(id(1), ParamAutomation::Present, None);
    assert_eq!(shared.host.automation(), mode(false, false));
}

#[test]
fn mapped_and_learned_controllers_move_parameters_and_show_in_menus() {
    use super::MappedController;
    use crate::{ContextMenuItem, ContextMenuTarget, MidiController, MidiMapEntry};
    use nova_plugin_api::{
        InputEvent, MidiEvent, PluginContextMenuExtension, PluginMidiMappingExtension,
    };

    struct Silent;
    impl crate::Dsp for Silent {
        type Sample = f32;

        fn new(_: &crate::DspContext, _: &[f32]) -> Self {
            Silent
        }
        fn process(&mut self, _: &mut crate::Block<'_>) {}
    }
    static MAP: [MidiMapEntry; 1] = [MidiMapEntry {
        param: 0,
        channel: None,
        controller: MidiController::Cc(7),
    }];
    use nova_params::{ParamKind, ParamSpec};
    static PARAMS: [ParamSpec; 2] = [
        ParamSpec::new("gain", ParamKind::Float, 0.0, 2.0, 1.0),
        ParamSpec::new("tone", ParamKind::Float, 0.0, 1.0, 0.5),
    ];
    static LEARNING: crate::PluginInfo = crate::PluginInfo {
        params: &PARAMS,
        midi_input: true,
        midi_learn: true,
        midi_map: &MAP,
        ..crate::offline::tests::INFO
    };
    let cc = |number: u8, value: u8| {
        InputEvent::Midi(MidiEvent {
            time: 0,
            port_index: 0,
            data: [0xb0, number, value],
        })
    };
    let shared = shared_for(&LEARNING);
    let processor = super::NovaProcessor::<Silent>::new(shared.clone(), 48_000.0, 64, None);
    let (first, second) = (&LEARNING.params[0], &LEARNING.params[1]);

    // plugin.toml's mapping, on any channel; other controllers stay MIDI.
    assert_eq!(
        processor.midi_controller(&cc(7, 127)),
        Some(MappedController::Set {
            index: 0,
            value: first.max
        })
    );
    assert_eq!(shared.params.get_at(0), first.max);
    assert_eq!(processor.midi_controller(&cc(8, 127)), None);
    let mapping = crate::shared::MidiMappingExtension(shared.clone());
    assert_eq!(
        mapping.controller_param(0, 4, MidiController::Cc(7)),
        Some(first.id)
    );

    // A learn takes the next controller, which then moves the parameter on its channel.
    let menu = crate::shared::ContextMenuExtension(shared.clone());
    let target = ContextMenuTarget::Param(second.id);
    let label = |items: &[ContextMenuItem], index: usize| match &items[index] {
        ContextMenuItem::Entry {
            label, action_id, ..
        } => (label.clone(), *action_id),
        other => panic!("{other:?}"),
    };
    let (text, learn) = label(&menu.items(target), 0);
    assert_eq!(text, "MIDI Learn");
    assert!(menu.perform(target, learn));
    assert_eq!(label(&menu.items(target), 0).0, "Cancel MIDI Learn");
    assert_eq!(
        processor.midi_controller(&cc(20, 64)),
        Some(MappedController::Learned),
        "learned"
    );
    assert!(
        processor
            .midi_controller(&cc(20, 0))
            .is_some_and(|mapped| matches!(mapped, MappedController::Set { index: 1, .. }))
    );
    assert_eq!(
        mapping.controller_param(0, 0, MidiController::Cc(20)),
        Some(second.id)
    );
    assert_eq!(mapping.controller_param(0, 1, MidiController::Cc(20)), None);

    // A host's live controller (VST3 IMidiLearn) completes a learn too.
    let learn_live = crate::shared::MidiLearnExtension(shared.clone());
    use nova_plugin_api::PluginMidiLearnExtension;
    assert!(
        !learn_live.on_live_controller(0, 2, MidiController::Cc(30)),
        "nothing waits"
    );
    assert!(menu.perform(target, learn));
    assert!(learn_live.on_live_controller(0, 2, MidiController::Cc(30)));
    assert_eq!(
        mapping.controller_param(0, 2, MidiController::Cc(30)),
        Some(second.id)
    );
    assert!(menu.perform(target, learn));
    assert_eq!(
        processor.midi_controller(&cc(20, 64)),
        Some(MappedController::Learned)
    );

    // Saved with the session, and back from it.
    shared.save_midi_map_changes();
    let saved = shared.save_state_bytes().unwrap();
    let items = menu.items(target);
    let (text, forget) = label(&items, 1);
    assert_eq!(text, "Forget CC 20 on channel 1");
    assert!(menu.perform(target, forget));
    assert_eq!(mapping.controller_param(0, 0, MidiController::Cc(20)), None);
    shared
        .restore_state_bytes(&saved, crate::shared::Restore::Session)
        .unwrap();
    assert_eq!(
        mapping.controller_param(0, 0, MidiController::Cc(20)),
        Some(second.id),
        "the session's learned controller"
    );
}

#[test]
fn tapers_become_display_curves_for_hosts_that_draw_their_own_controls() {
    use nova_params::{ParamKind, ParamSpec, Taper};
    use nova_plugin_api::{DisplayCurve, PluginParamsQuery};
    static PARAMS: [ParamSpec; 4] = [
        ParamSpec {
            taper: Taper::Log,
            ..ParamSpec::new("cutoff", ParamKind::Float, 20.0, 20_000.0, 1_000.0)
        },
        ParamSpec {
            taper: Taper::Power,
            skew: 0.5,
            ..ParamSpec::new("time", ParamKind::Float, 0.0, 10.0, 1.0)
        },
        ParamSpec {
            taper: Taper::Power,
            skew: 3.0,
            ..ParamSpec::new("depth", ParamKind::Float, 0.0, 1.0, 0.5)
        },
        ParamSpec::new("mix", ParamKind::Float, 0.0, 1.0, 0.5),
    ];
    static INFO: crate::PluginInfo = crate::PluginInfo {
        params: &PARAMS,
        ..crate::offline::tests::INFO
    };
    let params = crate::shared::ParamsExtension(shared_for(&INFO));
    let curve = |index: usize| params.display_curve(PARAMS[index].id);
    assert_eq!(curve(0), DisplayCurve::Logarithmic);
    // skew 0.5: value = travel squared.
    assert_eq!(curve(1), DisplayCurve::Squared);
    assert_eq!(curve(2), DisplayCurve::CubeRoot);
    assert_eq!(curve(3), DisplayCurve::Linear);
}

#[cfg(target_os = "macos")]
#[test]
fn the_hosts_workgroup_reaches_the_audio_thread_and_goes_with_the_host() {
    use nova_plugin_api::{AudioWorkgroup, PluginAudioWorkgroupExtension};
    #[link(name = "AudioToolbox", kind = "framework")]
    unsafe extern "C" {
        fn AudioWorkIntervalCreate(
            name: *const std::ffi::c_char,
            clock: u32,
            attributes: *mut std::ffi::c_void,
        ) -> *mut std::ffi::c_void;
        fn os_release(object: *mut std::ffi::c_void);
    }
    // SAFETY: a static name, `OS_CLOCK_MACH_ABSOLUTE_TIME`, no attributes.
    let raw = unsafe { AudioWorkIntervalCreate(c"nova".as_ptr(), 32, std::ptr::null_mut()) };
    // SAFETY: a live workgroup; the creation's reference is released after.
    let group = unsafe { AudioWorkgroup::retain_raw(raw) }.unwrap();
    // SAFETY: the reference `AudioWorkIntervalCreate` returned.
    unsafe { os_release(raw) };

    let shared = bare_shared();
    let extension = crate::shared::AudioWorkgroupExtension(shared.clone());
    let (mut current, mut seen) = (None, 0);
    extension.workgroup_changed(Some(group.clone()));
    shared.host.take_workgroup(&mut current, &mut seen);
    assert_eq!(current.as_ref(), Some(&group));
    assert!(current.as_ref().unwrap().join().is_some());
    extension.workgroup_changed(None);
    shared.host.take_workgroup(&mut current, &mut seen);
    assert!(current.is_none());
}

/// The segments a DSP with `MIN_SEGMENT = MIN` sees for one 64-frame block with a gain
/// change at sample `at`: `(length, gain)` per `process` call.
fn segments_with_min_segment<const MIN: u32>(at: u32) -> Vec<(usize, f32)> {
    use nova_plugin_api::{
        ActiveProcessor, AudioPortBuffer, AudioProcessBuffer, EventBuffer, EventLists, InputEvent,
        InputEvents, OutputEvents, ParamValueEvent, ProcessContext,
    };

    struct Segments<const MIN: u32> {
        seen: Vec<(usize, f32)>,
    }
    impl<const MIN: u32> crate::Dsp for Segments<MIN> {
        type Sample = f32;

        const MIN_SEGMENT: u32 = MIN;
        fn new(_: &crate::DspContext, _: &[f32]) -> Self {
            Self {
                seen: Vec::with_capacity(8),
            }
        }
        fn process(&mut self, block: &mut crate::Block<'_>) {
            self.seen.push((block.len(), block.param(0)));
        }
    }

    let shared = bare_shared();
    let mut processor = super::NovaProcessor::<Segments<MIN>>::new(shared, 48_000.0, 64, None);
    let spec = &crate::offline::tests::INFO.params[0];
    let events = [InputEvent::ParamValue(ParamValueEvent {
        time: at,
        param_id: spec.id,
        value: spec.normalize(0.5),
        note_id: -1,
        port_index: -1,
        channel: -1,
        key: -1,
    })];
    let mut input = [[0.25_f32; 64]; 2];
    let mut output = [[0.0_f32; 64]; 2];
    let mut inputs = [input[0].as_mut_ptr(), input[1].as_mut_ptr()];
    let mut outputs = [output[0].as_mut_ptr(), output[1].as_mut_ptr()];
    let port = |pointers: &mut [*mut f32; 2]| AudioPortBuffer {
        data32: pointers.as_mut_ptr(),
        data64: std::ptr::null_mut(),
        channel_count: 2,
        latency: 0,
        constant_mask: 0,
    };
    let in_ports = [port(&mut inputs)];
    let mut out_ports = [port(&mut outputs)];
    // SAFETY: two channels of 64 samples per port, alive for the call.
    let audio =
        unsafe { AudioProcessBuffer::from_raw_buffers(&in_ports, &mut out_ports, 64) }.unwrap();
    let mut sent = EventBuffer::with_capacity(16, 0);
    let lists = EventLists {
        input: InputEvents::from_slice(&events),
        output: OutputEvents::from_buffer(&mut sent),
    };
    processor
        .process(ProcessContext::new(64, audio, lists, None))
        .unwrap();
    processor.engine.dsp.as_static().seen.clone()
}

#[test]
fn automation_splits_the_block_at_the_change_unless_min_segment_is_u32_max() {
    let before = crate::offline::tests::INFO.params[0].default as f32;
    // Exact placement: the old value until sample 16, the new one after.
    assert_eq!(
        segments_with_min_segment::<1>(16),
        vec![(16, before), (48, 0.5)]
    );
    // Block-start: one segment, the block's last value from its first sample.
    assert_eq!(
        segments_with_min_segment::<{ u32::MAX }>(16),
        vec![(64, 0.5)]
    );
}

#[test]
fn the_default_min_segment_is_32_and_applies_closer_changes_at_the_earlier_split() {
    struct Defaults;
    impl crate::Dsp for Defaults {
        type Sample = f32;

        fn new(_: &crate::DspContext, _: &[f32]) -> Self {
            Self
        }
        fn process(&mut self, _: &mut crate::Block<'_>) {}
    }
    assert_eq!(<Defaults as crate::Dsp>::MIN_SEGMENT, 32);

    let before = crate::offline::tests::INFO.params[0].default as f32;
    // 16 samples in: too close to the block's start, so it applies from sample 0.
    assert_eq!(segments_with_min_segment::<32>(16), vec![(64, 0.5)]);
    // 40 samples in: far enough for its own segment, at its exact sample.
    assert_eq!(
        segments_with_min_segment::<32>(40),
        vec![(40, before), (24, 0.5)]
    );
}

/// clap-validator 0.4.1 refuses a block whose output events go back in time. A mapped
/// controller late in the block and a note the DSP ends early in it must still reach the
/// host in time order (Nova Synth's CC 71 against its voices' note ends).
#[test]
fn a_mapped_controller_and_the_dsps_note_ends_reach_the_host_in_time_order() {
    use crate::{MidiController, MidiMapEntry};
    use nova_plugin_api::{
        ActiveProcessor, AudioPortBuffer, AudioProcessBuffer, EventBuffer, EventLists, InputEvent,
        InputEvents, MidiEvent, OutputEvent, OutputEvents, ProcessContext,
    };

    struct EndsEarly;
    impl crate::Dsp for EndsEarly {
        type Sample = f32;

        fn new(_: &crate::DspContext, _: &[f32]) -> Self {
            EndsEarly
        }
        fn process(&mut self, block: &mut crate::Block<'_>) {
            block.end_note(crate::NoteEnd {
                time: 8,
                key: 60,
                channel: 0,
                port: 0,
                note_id: -1,
            });
        }
    }
    static MAP: [MidiMapEntry; 1] = [MidiMapEntry {
        param: 0,
        channel: None,
        controller: MidiController::Cc(7),
    }];
    static MAPPED: crate::PluginInfo = crate::PluginInfo {
        midi_input: true,
        midi_map: &MAP,
        ..crate::offline::tests::INFO
    };

    let mut processor =
        super::NovaProcessor::<EndsEarly>::new(shared_for(&MAPPED), 48_000.0, 64, None);
    let events = [InputEvent::Midi(MidiEvent {
        time: 40,
        port_index: 0,
        data: [0xb0, 7, 100],
    })];
    let mut input = [[0.0_f32; 64]; 2];
    let mut output = [[0.0_f32; 64]; 2];
    let mut inputs = [input[0].as_mut_ptr(), input[1].as_mut_ptr()];
    let mut outputs = [output[0].as_mut_ptr(), output[1].as_mut_ptr()];
    let port = |pointers: &mut [*mut f32; 2]| AudioPortBuffer {
        data32: pointers.as_mut_ptr(),
        data64: std::ptr::null_mut(),
        channel_count: 2,
        latency: 0,
        constant_mask: 0,
    };
    let in_ports = [port(&mut inputs)];
    let mut out_ports = [port(&mut outputs)];
    // SAFETY: two channels of 64 samples per port, alive for the call.
    let audio =
        unsafe { AudioProcessBuffer::from_raw_buffers(&in_ports, &mut out_ports, 64) }.unwrap();
    let mut sent = EventBuffer::with_capacity(16, 0);
    let lists = EventLists {
        input: InputEvents::from_slice(&events),
        output: OutputEvents::from_buffer(&mut sent),
    };
    processor
        .process(ProcessContext::new(64, audio, lists, None))
        .unwrap();

    let sent: Vec<(u32, bool)> = sent
        .iter()
        .map(|event| (event.time(), matches!(event, OutputEvent::ParamValue(_))))
        .collect();
    // The block splits at the controller, so the DSP ends a note in each segment.
    assert_eq!(sent, [(8, false), (40, true), (48, false)]);
}

#[test]
fn a_note_effect_keeps_being_called_between_its_notes() {
    use nova_plugin_api::{
        ActiveProcessor, AudioProcessBuffer, EventBuffer, EventLists, InputEvents, OutputEvents,
        ProcessContext, ProcessStatus,
    };
    // With no output to be quiet, "continue if not quiet" would let a host stop calling an
    // arpeggiator between the keys it holds.
    static NOTES: crate::PluginInfo = crate::PluginInfo {
        kind: crate::PluginKind::NoteEffect,
        ..crate::offline::tests::INFO
    };
    struct Idle;
    impl crate::Dsp for Idle {
        type Sample = f32;

        fn new(_: &crate::DspContext, _: &[f32]) -> Self {
            Idle
        }
        fn process(&mut self, _: &mut crate::Block<'_>) {}
    }
    let mut processor = super::NovaProcessor::<Idle>::new(shared_for(&NOTES), 48_000.0, 64, None);
    // SAFETY: no ports, nothing to point at.
    let audio = unsafe { AudioProcessBuffer::from_raw_buffers(&[], &mut [], 64) }.unwrap();
    let mut sent = EventBuffer::with_capacity(16, 0);
    let lists = EventLists {
        input: InputEvents::from_slice(&[]),
        output: OutputEvents::from_buffer(&mut sent),
    };
    let status = processor
        .process(ProcessContext::new(64, audio, lists, None))
        .unwrap();
    assert_eq!(status, ProcessStatus::Continue);
}
