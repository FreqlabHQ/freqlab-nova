use super::buses::{channel_layouts_for, port_layout_of};
use super::*;
use crate::extensions::{PortLayout, PortRequest};

#[test]
fn descriptions_round_trip_through_their_ids() {
    let description = AuDescription::new("aufx", "NvGn", "Frql").unwrap();
    assert_eq!(description.id(), "aufx:NvGn:Frql");
    assert_eq!(AuDescription::from_id("aufx:NvGn:Frql"), Some(description));
    assert_eq!(AuDescription::from_id("aufx:NvGn"), None);
    assert_eq!(AuDescription::new("toolong", "x", "y"), None);
    assert!(!description.takes_midi());
    assert!(
        AuDescription::from_id("aumu:NvSy:Frql")
            .unwrap()
            .is_instrument()
    );
}

#[test]
fn the_system_registry_lists_apples_own_units() {
    let components = registered_components();
    // Apple's AUs ship with macOS (AUDelay, AUMatrixReverb, DLSMusicDevice...).
    assert!(
        components
            .iter()
            .any(|c| c.description.manufacturer == fourcc(b"appl")),
        "{} components",
        components.len()
    );
}

fn render_state(frames: u32) -> RenderState {
    RenderState {
        scratch: Scratch::new(Precision::F32, 0, 0, 16),
        input_offsets: Vec::new(),
        sample_time: 0.0,
        midi_out: EventBuffer::default(),
        frames,
        sysex: [0; render::SYSEX_BYTES],
        sysex_len: 0,
        event_lists: 0,
    }
}

/// A MIDIEventList as CoreMIDI lays it out: protocol, packet count, then each packet's
/// timestamp, word count and words.
fn event_list(packets: &[(u64, &[u32])]) -> Vec<u32> {
    let mut words = vec![1, packets.len() as u32];
    for (stamp, data) in packets {
        words.push(*stamp as u32);
        words.push((*stamp >> 32) as u32);
        words.push(data.len() as u32);
        words.extend_from_slice(data);
    }
    words
}

#[test]
fn ump_output_becomes_midi_sysex_and_midi_2_events() {
    let mut state = render_state(64);
    let list = event_list(&[
        // A MIDI 1.0 note on (MT 2) at sample 5, and a CC in the same packet.
        (5, &[0x2090_3C64, 0x20B0_0140]),
        // MIDI 2.0 note on (MT 4), on cable 0, past the chunk: clamped to its end.
        (900, &[0x4090_3C00, 0xC000_0000]),
        // SysEx F0 7D 01 02 03 04 05 06 07 F7 in two SysEx7 packets (start, end).
        (7, &[0x3016_7D01, 0x0203_0405, 0x3032_0607, 0x0000_0000]),
        // A utility (MT 0) message is dropped.
        (8, &[0x0000_0000]),
    ]);
    // SAFETY: an event list laid out as CoreMIDI's.
    let status = unsafe { render::midi_event_list(&mut state, 2, list.as_ptr() as *const c_void) };
    assert_eq!(status, 0);
    assert_eq!(state.event_lists, 1);
    let events: Vec<_> = state.midi_out.iter().copied().collect();
    assert_eq!(events.len(), 4, "{events:?}");
    assert_eq!(
        events[0].kind,
        EventKind::Midi {
            port: 2,
            data: [0x90, 0x3C, 0x64]
        }
    );
    assert_eq!(events[0].time, 5);
    assert_eq!(
        events[1].kind,
        EventKind::Midi {
            port: 2,
            data: [0xB0, 0x01, 0x40]
        }
    );
    // In time order: the SysEx (sample 7) before the clamped MIDI 2.0 note.
    assert!(matches!(events[2].kind, EventKind::SysEx { port: 2, .. }));
    assert_eq!(events[2].time, 7);
    assert_eq!(
        state.midi_out.sysex(&events[2]),
        Some(&[0xF0, 0x7D, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0xF7][..])
    );
    assert_eq!(
        events[3].kind,
        EventKind::Midi2 {
            port: 2,
            data: [0x4090_3C00, 0xC000_0000, 0, 0]
        }
    );
    assert_eq!(events[3].time, 63);
    // A continuation without its start is dropped, and a null list refused.
    state.midi_out.clear();
    let orphan = event_list(&[(0, &[0x3022_0102, 0])]);
    // SAFETY: as above.
    unsafe { render::midi_event_list(&mut state, 0, orphan.as_ptr() as *const c_void) };
    assert!(state.midi_out.is_empty());
    // SAFETY: null is refused before anything is read.
    let status = unsafe { render::midi_event_list(&mut state, 0, ptr::null()) };
    assert_eq!(status, -50);
}

#[test]
fn an_event_list_with_an_overlong_packet_ends_there() {
    let mut state = render_state(64);
    // A packet can't hold 65 words: what follows it can't be found, so it isn't read.
    let overlong = [0x2090_3C64_u32; 65];
    let list = event_list(&[(1, &[0x2090_3C64]), (2, &overlong), (3, &[0x2080_3C00])]);
    // SAFETY: an event list laid out as CoreMIDI's.
    let status = unsafe { render::midi_event_list(&mut state, 0, list.as_ptr() as *const c_void) };
    assert_eq!(status, 0);
    let events: Vec<_> = state.midi_out.iter().copied().collect();
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(
        events[0].kind,
        EventKind::Midi {
            port: 0,
            data: [0x90, 0x3C, 0x64]
        }
    );
}

#[test]
fn ump_packets_with_a_status_of_another_kind_are_dropped() {
    let mut state = render_state(64);
    // A channel-voice packet with a system status, a system packet with the undefined
    // F4, then a real clock.
    let list = event_list(&[(0, &[0x20F8_0000, 0x10F4_0000, 0x10F8_0000])]);
    // SAFETY: an event list laid out as CoreMIDI's.
    unsafe { render::midi_event_list(&mut state, 1, list.as_ptr() as *const c_void) };
    let events: Vec<_> = state.midi_out.iter().copied().collect();
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(
        events[0].kind,
        EventKind::Midi {
            port: 1,
            data: [0xF8, 0, 0]
        }
    );
}

#[test]
fn packet_list_bytes_become_whole_messages() {
    let mut out = EventBuffer::default();
    render::push_midi(
        &mut out,
        9,
        &[
            0x90, 60, 100,  // a note on
            0x40, // data with no status
            0xC2, 7, // a two-byte message
            0xF0, 1, 2, 0xF7, // a SysEx
            0xF4, 0xF7, // an undefined status and a stray end
            0xF8, // a clock
            0xB0, 7, // a controller cut short
        ],
    );
    let events: Vec<_> = out.iter().copied().collect();
    let midi = |data| EventKind::Midi { port: 0, data };
    assert_eq!(events.len(), 5, "{events:?}");
    assert_eq!(events[0].kind, midi([0x90, 60, 100]));
    assert_eq!(events[1].kind, midi([0xC2, 7, 0]));
    assert_eq!(out.sysex(&events[2]), Some(&[0xF0, 1, 2, 0xF7][..]));
    assert_eq!(events[3].kind, midi([0xF8, 0, 0]));
    assert_eq!(events[4].kind, midi([0xB0, 7, 0]));
    assert!(events.iter().all(|event| event.time == 9));
}

#[test]
fn a_unit_that_takes_64_bit_formats_renders_into_f64_buffers_as_they_are() {
    // Apple's scheduled sound player (a generator); with nothing scheduled it renders
    // silence.
    let Some(description) = AuDescription::from_id("augn:sspl:appl") else {
        return;
    };
    let Ok(mut player) = AuInstance::new(description) else {
        eprintln!("SKIP: no AUScheduledSoundPlayer on this system");
        return;
    };
    // macOS 15's player takes 32-bit formats only (macOS 26's takes 64-bit ones too);
    // tests/au.rs also renders 64-bit samples through Nova Widener's native AU.
    if !player.supports_double_precision() {
        eprintln!("SKIP: this system's AUScheduledSoundPlayer takes no 64-bit formats");
        return;
    }
    player.set_precision(Precision::F64).unwrap();
    let outputs: usize = player.bus_channels(false).iter().map(|&c| c as usize).sum();
    assert!(outputs > 0);
    let mut processor = player.activate(48_000.0, 256).unwrap();
    assert!(
        player.supports_double_precision(),
        "reported while active too"
    );
    let mut output = vec![vec![f64::NAN; 256]; outputs];
    let events_in = EventBuffer::default();
    let mut events_out = EventBuffer::default();
    for _ in 0..4 {
        processor.process_block_f64(256, &[], &mut output, (&events_in, &mut events_out), None);
    }
    assert_eq!(processor.render_errors(), 0);
    assert!(
        output.iter().flatten().all(|x| *x == 0.0),
        "the unit wrote silence"
    );
}

#[test]
fn a_completion_hands_over_its_value_or_times_out_and_returns_late_ones() {
    use std::time::Duration;
    let completion = v3::Completion::<u32>::new();
    let handler = completion.clone();
    let sender = std::thread::spawn(move || handler.complete(7));
    assert_eq!(completion.wait(Duration::from_secs(5)), Some(7));
    assert_eq!(sender.join().unwrap(), None, "taken by the waiter");
    assert_eq!(
        completion.complete(8),
        Some(8),
        "a second answer goes back to its sender"
    );

    let abandoned = v3::Completion::<u32>::new();
    let started = std::time::Instant::now();
    assert_eq!(abandoned.wait(Duration::from_millis(50)), None);
    assert!(started.elapsed() >= Duration::from_millis(50));
    assert_eq!(
        abandoned.complete(9),
        Some(9),
        "a late answer goes back to be disposed of"
    );
}

#[test]
fn v3_listing_reports_only_v3_units_and_v2_units_say_they_are_not() {
    assert!(v3_components().iter().all(AuComponentInfo::is_v3));
    let delay = registered_components()
        .into_iter()
        .find(|c| c.description == AuDescription::new("aufx", "dely", "appl").unwrap())
        .expect("AUDelay ships with macOS");
    assert!(!delay.is_v3());
}

/// libtest's main thread is blocked joining this one, so this shows whether AudioToolbox
/// needs the main run loop to finish creating a v3 unit (it doesn't, on macOS 26).
#[test]
fn a_v3_unit_is_created_off_the_main_thread_while_the_main_thread_is_blocked() {
    let Some(unit) = v3_components().into_iter().next() else {
        println!("SKIP: no version 3 Audio Unit is installed");
        return;
    };
    for options in [
        AuInstantiateOptions::default(),
        AuInstantiateOptions {
            av_audio_unit: true,
            ..Default::default()
        },
        AuInstantiateOptions {
            loading: AuLoading::InProcess,
            ..Default::default()
        },
    ] {
        let instance = AuInstance::instantiate(unit.description, options)
            .unwrap_or_else(|error| panic!("{} with {options:?}: {error}", unit.full_name));
        assert!(instance.info().is_v3());
        assert_eq!(instance.au_audio_unit().is_some(), options.av_audio_unit);
        if !unit.can_load_in_process() {
            assert_eq!(
                instance.is_loaded_out_of_process(),
                Some(true),
                "a unit that can't load in process runs in its extension anyway"
            );
        }
    }
}

#[test]
fn an_unknown_unit_is_an_error_from_instantiate() {
    let missing = AuDescription::new("aufx", "Nope", "Zzzz").unwrap();
    assert!(matches!(
        AuInstance::instantiate(missing, AuInstantiateOptions::default()),
        Err(HostError::UnknownPlugin(_))
    ));
}

#[test]
fn a_unit_of_the_other_api_is_refused_rather_than_hosted_in_its_place() {
    // Apple's delay is an AU v2 component on every Mac.
    let delay = AuDescription::new("aufx", "dely", "appl").unwrap();
    let v3_only = AuInstantiateOptions {
        api: AuApi::V3,
        ..AuInstantiateOptions::default()
    };
    assert!(matches!(
        AuInstance::instantiate(delay, v3_only),
        Err(HostError::UnknownPlugin(message)) if message.contains("no AUv3")
    ));
    assert!(matches!(
        AuInstance::new_with_api(delay, AuApi::V3),
        Err(HostError::UnknownPlugin(_))
    ));
    assert!(AuInstance::new_with_api(delay, AuApi::V2).is_ok());
}

#[test]
fn host_callbacks_read_what_the_render_thread_published() {
    const NO_TRANSPORT: OSStatus = -10879;
    let time = render::HostTime::new(48_000.0);
    let data = &raw const time as *mut c_void;
    let (mut beat, mut tempo) = (-1.0, -1.0);
    // SAFETY: here and in every call below, the `HostTime` above, and locals or null as
    // the unit's out-pointers.
    let status = unsafe { render::beat_and_tempo(data, &mut beat, &mut tempo) };
    assert_eq!(status, NO_TRANSPORT, "the host gave no transport yet");
    assert_eq!((beat, tempo), (-1.0, -1.0));

    let transport = Transport {
        playing: true,
        looping: true,
        tempo: Some(140.0),
        position_beats: Some(2.5),
        time_signature: Some((3, 8)),
        bar_start_beats: Some(1.5),
        loop_beats: Some((4.0, 8.0)),
        ..Transport::default()
    };
    time.publish(Some(&transport), 1000.0);
    // SAFETY: as above.
    let status = unsafe { render::beat_and_tempo(data, &mut beat, &mut tempo) };
    assert_eq!((status, beat, tempo), (0, 2.5, 140.0));
    // A unit may ask for one value only.
    // SAFETY: as above.
    let status = unsafe { render::beat_and_tempo(data, ptr::null_mut(), &mut tempo) };
    assert_eq!(status, 0);

    let (mut delta, mut numerator, mut denominator, mut downbeat) = (0, 0.0, 0, 0.0);
    // SAFETY: as above.
    let status = unsafe {
        render::musical_time(
            data,
            &mut delta,
            &mut numerator,
            &mut denominator,
            &mut downbeat,
        )
    };
    assert_eq!(status, 0);
    // Half a beat to the next one, at 140 beats a minute and 48 kHz.
    assert_eq!(delta, 10_286);
    assert_eq!((numerator, denominator, downbeat), (3.0, 8, 1.5));

    let state = || {
        let (mut playing, mut recording, mut changed, mut cycling) = (9, 9, 9, 9);
        let (mut sample, mut cycle_start, mut cycle_end) = (0.0, 0.0, 0.0);
        // SAFETY: as above.
        let status = unsafe {
            render::transport_state2(
                data,
                &mut playing,
                &mut recording,
                &mut changed,
                &mut sample,
                &mut cycling,
                &mut cycle_start,
                &mut cycle_end,
            )
        };
        assert_eq!(status, 0);
        (
            [playing, recording, changed, cycling],
            [sample, cycle_start, cycle_end],
        )
    };
    assert_eq!(state(), ([1, 0, 1, 1], [1000.0, 4.0, 8.0]));
    // Without a position from the transport, the frames rendered are the position.
    time.rendered_to(1256.0);
    assert_eq!(state().1[0], 1256.0);
    // The same transport again: playing didn't change.
    time.publish(Some(&transport), 1256.0);
    assert_eq!(state().0, [1, 0, 0, 1]);
    let positioned = Transport {
        position_seconds: Some(2.0),
        ..transport
    };
    time.publish(Some(&positioned), 1512.0);
    time.rendered_to(1768.0);
    assert_eq!(state().1[0], 96_000.0);
    // No transport: stopped, and the stop is a change.
    time.publish(None, 1768.0);
    assert_eq!(state(), ([0, 0, 1, 0], [1768.0, 0.0, 0.0]));
    // SAFETY: as above.
    let status = unsafe { render::beat_and_tempo(data, &mut beat, &mut tempo) };
    assert_eq!(status, NO_TRANSPORT);
    // SAFETY: null is refused before anything is read.
    let status = unsafe { render::beat_and_tempo(ptr::null_mut(), &mut beat, &mut tempo) };
    assert_eq!(status, -50);
}

#[test]
fn an_input_bus_the_host_never_described_is_given_silence() {
    #[repr(C)]
    struct TwoBuffers {
        count: u32,
        buffers: [AudioBuffer; 2],
    }
    const FRAMES: usize = 8;
    let mut state = RenderState {
        scratch: Scratch::new(Precision::F32, 1, 0, FRAMES),
        input_offsets: vec![0],
        ..render_state(FRAMES as u32)
    };
    let (channel, len) = state.scratch.channel_ptr(true, 0).unwrap();
    // SAFETY: the scratch's first input channel, `len` f32 samples.
    unsafe { std::slice::from_raw_parts_mut(channel.cast::<f32>(), len) }.fill(0.5);
    let mut render = |bus: u32| {
        let mut samples = [[1.0_f32; FRAMES]; 2];
        let mut list = TwoBuffers {
            count: 2,
            buffers: samples.each_mut().map(|samples| AudioBuffer {
                mNumberChannels: 1,
                mDataByteSize: size_of_val(samples) as u32,
                mData: samples.as_mut_ptr().cast(),
            }),
        };
        // SAFETY: the render state above as the refcon, and a buffer list laid out as
        // AudioToolbox's with two buffers of `FRAMES` samples each.
        let status = unsafe {
            render::render_input(
                (&raw mut state).cast(),
                ptr::null_mut(),
                ptr::null(),
                bus,
                FRAMES as u32,
                (&raw mut list).cast(),
            )
        };
        assert_eq!(status, 0);
        samples
    };
    // The bus the host described: its one channel, and silence where it has no more.
    assert_eq!(render(0), [[0.5; FRAMES], [0.0; FRAMES]]);
    // Any other bus: silence in every buffer, not the first bus's channels shifted.
    assert_eq!(render(7), [[0.0; FRAMES]; 2]);
}

fn port_request(channels: u32, layout: PortLayout) -> PortRequest {
    PortRequest {
        is_input: true,
        port_index: 0,
        channels,
        layout,
    }
}

#[test]
fn port_layouts_become_channel_layouts_and_back() {
    let cases = [
        port_request(1, PortLayout::Mono),
        port_request(2, PortLayout::Stereo),
        port_request(6, PortLayout::Surround(vec![0, 1, 2, 3, 4, 5])),
        // An order no tag has goes channel by channel and reads back as given.
        port_request(2, PortLayout::Surround(vec![1, 0])),
        port_request(
            16,
            PortLayout::ambisonic(nova_speakers::AmbisonicConfig::ACN_SN3D),
        ),
    ];
    for request in cases {
        let layouts = channel_layouts_for(&request).unwrap();
        let layout = layouts.first().expect("a layout");
        assert_eq!(layout.channels(), request.channels, "{request:?}");
        assert_eq!(
            port_layout_of(request.channels, Some(layout)),
            request.layout,
            "{request:?}"
        );
    }
    // A count alone sets no layout; a bus with none is mono or stereo by its count.
    assert_eq!(
        channel_layouts_for(&port_request(6, PortLayout::Channels)),
        Ok(Vec::new())
    );
    assert_eq!(port_layout_of(1, None), PortLayout::Mono);
    assert_eq!(port_layout_of(2, None), PortLayout::Stereo);
    assert_eq!(port_layout_of(6, None), PortLayout::Channels);
}

#[test]
fn a_map_no_tag_orders_is_described_then_offered_as_the_tags_of_its_speakers() {
    // 7.1.4 with the back pair before the side pair, as CLAP and VST3 have it: no tag has
    // that order, so its channels are described one by one, then the 7.1.4 tags follow.
    let seven_one_four = vec![0, 1, 2, 3, 4, 5, 9, 10, 12, 14, 15, 17];
    let request = port_request(12, PortLayout::Surround(seven_one_four.clone()));
    let layouts = channel_layouts_for(&request).unwrap();
    assert_eq!(layouts[0].tag, nova_speakers::au::USE_CHANNEL_DESCRIPTIONS);
    assert_eq!(
        port_layout_of(12, Some(&layouts[0])),
        PortLayout::Surround(seven_one_four.clone())
    );
    assert!(layouts.len() > 1, "{layouts:?}");
    let mut wanted = seven_one_four;
    wanted.sort_unstable();
    for layout in &layouts[1..] {
        assert_ne!(layout.tag, nova_speakers::au::USE_CHANNEL_DESCRIPTIONS);
        let PortLayout::Surround(mut speakers) = port_layout_of(12, Some(layout)) else {
            panic!("{layout:?} isn't surround");
        };
        speakers.sort_unstable();
        assert_eq!(speakers, wanted, "{layout:?}: the same speakers");
    }
}

#[test]
fn ambisonics_an_audio_unit_cant_express_are_refused() {
    use clap_sys::ext::ambisonic::{
        CLAP_AMBISONIC_NORMALIZATION_MAXN, CLAP_AMBISONIC_NORMALIZATION_SN2D,
        CLAP_AMBISONIC_ORDERING_ACN, CLAP_AMBISONIC_ORDERING_FUMA,
    };
    let ambisonic = |channels, ordering, normalization| {
        channel_layouts_for(&port_request(
            channels,
            PortLayout::Ambisonic {
                ordering,
                normalization,
            },
        ))
    };
    // First-order B-format has a tag; higher FuMa orders and SN2D have none.
    assert!(
        ambisonic(
            4,
            CLAP_AMBISONIC_ORDERING_FUMA,
            CLAP_AMBISONIC_NORMALIZATION_MAXN
        )
        .is_ok()
    );
    for (channels, ordering, normalization) in [
        (
            9,
            CLAP_AMBISONIC_ORDERING_FUMA,
            CLAP_AMBISONIC_NORMALIZATION_MAXN,
        ),
        (
            4,
            CLAP_AMBISONIC_ORDERING_ACN,
            CLAP_AMBISONIC_NORMALIZATION_SN2D,
        ),
    ] {
        assert!(matches!(
            ambisonic(channels, ordering, normalization),
            Err(HostError::InvalidArgument(_))
        ));
    }
}

#[test]
fn a_unit_announcing_its_class_info_changed_marks_its_state_changed() {
    let delay = AuDescription::new("aufx", "dely", "appl").unwrap();
    let mut unit = AuInstance::new(delay).unwrap();
    assert!(!unit.poll().contains(&crate::HostRequest::StateDirty));
    // What AudioToolbox calls when the unit notifies a change of `ClassInfo` (its own
    // editor loaded a sample, say), with the refcon the instance registered.
    let refcon = &*unit.unit.changes as *const std::sync::atomic::AtomicU32 as *mut c_void;
    // SAFETY: the instance's own refcon, alive as long as the unit.
    unsafe {
        unit::property_changed(
            refcon,
            unit.raw(),
            kAudioUnitProperty_ClassInfo,
            kAudioUnitScope_Global,
            0,
        )
    };
    assert!(unit.poll().contains(&crate::HostRequest::StateDirty));
    assert!(
        !unit.poll().contains(&crate::HostRequest::StateDirty),
        "once"
    );
    // The host restoring state doesn't tell it back.
    let state = unit.save_state().unwrap();
    unit.load_state(&state).unwrap();
    assert!(!unit.poll().contains(&crate::HostRequest::StateDirty));
}
