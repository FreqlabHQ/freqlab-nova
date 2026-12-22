//! Nova Synth through its real CLAP entry: note handling in Nova's processor, not just the
//! DSP.

use nova::plugin::testing::{self, ClapTestHost, TestEvent, TestOutput};
use nova_synth::nova_generated::param;

fn host(max_block: u32) -> ClapTestHost {
    nova::test_host!(nova_synth, max_block)
}

/// The left channel's peak.
fn peak(output: &TestOutput) -> f32 {
    testing::peak(&output.audio[0])
}

/// Blocks of silence until the plugin reports a NOTE_END (or `limit` blocks pass).
fn note_ends_within(host: &mut ClapTestHost, limit: usize) -> Vec<(u32, i16, i32)> {
    for _ in 0..limit {
        let out = host.process(256, &[], &[], None);
        if !out.note_ends.is_empty() {
            return out.note_ends;
        }
    }
    Vec::new()
}

#[test]
fn an_instrument_has_no_audio_input_and_plays_notes() {
    let mut host = host(512);
    assert_eq!(host.input_channels(), 0);
    let out = host.process(512, &[], &[TestEvent::note_on(100, 60, 1.0, 7)], None);
    assert!(
        out.audio[0][..100].iter().all(|s| *s == 0.0),
        "silent before the note"
    );
    assert!(peak(&out) > 0.01, "sounding after it");
}

#[test]
fn a_release_by_note_id_alone_ends_the_voice() {
    let mut host = host(512);
    host.process(256, &[], &[TestEvent::note_on(0, 60, 1.0, 42)], None);
    // Key -1: CLAP's wildcard. The note ID alone names the voice.
    host.process(256, &[], &[TestEvent::note_off(0, -1, 42)], None);
    let ends = note_ends_within(&mut host, 400);
    assert_eq!(
        ends.first().map(|end| end.2),
        Some(42),
        "NOTE_END for note 42"
    );
}

#[test]
fn a_note_off_in_a_zero_length_call_is_not_lost() {
    let mut host = host(512);
    host.process(
        256,
        &[],
        &[
            TestEvent::param(0, param::RELEASE, 0.0),
            TestEvent::note_on(0, 64, 1.0, 5),
        ],
        None,
    );
    host.process(0, &[], &[TestEvent::note_off(0, 64, 5)], None);
    let ends = note_ends_within(&mut host, 100);
    assert_eq!(
        ends.first().map(|end| end.1),
        Some(64),
        "the release reached the DSP"
    );
}

#[test]
fn notes_in_an_oversized_block_start_at_their_time() {
    let mut host = host(128);
    let out = host.process(1000, &[], &[TestEvent::note_on(700, 60, 1.0, -1)], None);
    assert!(
        out.audio[0][..700].iter().all(|s| *s == 0.0),
        "nothing before sample 700"
    );
    assert!(
        out.audio[0][700..].iter().any(|s| s.abs() > 0.001),
        "the note plays in chunk 6"
    );
}

#[test]
fn loading_a_state_while_active_stops_the_old_preset() {
    let mut host = host(512);
    let preset = host.save_state();
    host.process(512, &[], &[TestEvent::note_on(0, 60, 1.0, -1)], None);
    assert!(host.load_state(&preset));
    let out = host.process(512, &[], &[], None);
    assert_eq!(peak(&out), 0.0, "state_loaded reset the voices");
}

#[test]
fn all_notes_off_keeps_release_tails_and_all_sound_off_cuts() {
    let mut host = host(512);
    // Release 2 s: still clearly audible a block after CC 123.
    host.process(
        256,
        &[],
        &[
            TestEvent::param(0, param::RELEASE, 0.85),
            TestEvent::note_on(0, 60, 1.0, -1),
        ],
        None,
    );
    host.process(
        256,
        &[],
        &[TestEvent::Midi {
            time: 0,
            data: [0xb0, 123, 0],
        }],
        None,
    );
    assert!(
        peak(&host.process(256, &[], &[], None)) > 0.01,
        "CC 123 releases"
    );
    host.process(
        256,
        &[],
        &[TestEvent::Midi {
            time: 0,
            data: [0xb0, 120, 0],
        }],
        None,
    );
    assert_eq!(peak(&host.process(256, &[], &[], None)), 0.0, "CC 120 cuts");
}

#[test]
fn the_dry_bus_is_a_second_output_with_the_unfiltered_voices() {
    let mut host = host(512);
    assert_eq!(host.output_ports(), &[2, 2]);
    // A low cutoff: the main output is much quieter than the dry bus.
    host.process(
        512,
        &[],
        &[
            TestEvent::param(0, param::CUTOFF, 0.0),
            TestEvent::note_on(0, 72, 1.0, -1),
        ],
        None,
    );
    let out = host.process(512, &[], &[], None);
    let (main, dry) = (
        testing::peak(&out.ports[0][0]),
        testing::peak(&out.ports[1][0]),
    );
    assert!(dry > 0.05, "dry bus sounding: {dry}");
    assert!(main < dry * 0.5, "main is filtered: {main} vs {dry}");
}

#[test]
fn the_host_can_pick_main_only_or_main_and_dry_outputs() {
    let mut host = host(512);
    let configs = host.audio_ports_configs();
    let names: Vec<(u32, &str)> = configs.iter().map(|c| (c.id, c.name.as_str())).collect();
    assert_eq!(names, [(0, "Main + Dry"), (1, "Main only")]);
    let ports: Vec<(u32, u32)> = configs
        .iter()
        .map(|c| (c.input_ports, c.output_ports))
        .collect();
    assert_eq!(ports, [(0, 2), (0, 1)]);
    for config in &configs {
        assert_eq!(config.main_input_channels, None, "an instrument");
        assert_eq!(config.main_output_channels, Some(2));
    }
    assert_eq!(host.current_audio_ports_config(), Some(0));
    // audio-ports-config-info describes a configuration before it's selected.
    assert_eq!(host.audio_ports_config_channels(1, false), [2]);
    assert_eq!(host.audio_ports_config_channels(0, false), [2, 2]);
    // Selecting needs the plugin inactive.
    assert!(!host.select_audio_ports_config_in_place(1));
    assert!(host.select_audio_ports_config(1));
    assert_eq!(host.current_audio_ports_config(), Some(1));
    assert_eq!(host.output_ports(), &[2], "the Dry Out port is gone");
    host.process(512, &[], &[TestEvent::note_on(0, 72, 1.0, -1)], None);
    let out = host.process(512, &[], &[], None);
    assert_eq!(out.ports.len(), 1);
    assert!(peak(&out) > 0.01, "the main output still plays");
    // The port can't be switched on while it doesn't exist; unknown ids are refused.
    assert!(!host.set_port_active(false, 1, true));
    assert!(!host.select_audio_ports_config(7));
    // Back to both outputs: Dry Out sounds again.
    assert!(host.select_audio_ports_config(0));
    assert_eq!(host.output_ports(), &[2, 2]);
    host.process(512, &[], &[TestEvent::note_on(0, 72, 1.0, -1)], None);
    let out = host.process(512, &[], &[], None);
    let level = testing::peak(&out.ports[1][0]);
    assert!(level > 0.05, "dry bus sounding: {level}");
}

#[test]
fn the_dry_bus_starts_switched_off_for_vst3_style_hosts_only() {
    let host = host(512);
    // Nova's default-active extension, for wrappers with a per-bus switch.
    assert_eq!(host.port_default_active(false, 0), Some(true), "main out");
    assert_eq!(host.port_default_active(false, 1), Some(false), "Dry Out");
    // CLAP ports all start active, so a CLAP host gets the dry signal without asking.
    assert_eq!(host.output_ports(), &[2, 2]);
}

#[test]
fn reports_its_release_as_the_tail() {
    let mut host = host(512);
    // Right after activation, before any block: hosts read it then.
    let at_activation = host.tail().expect("tail extension");
    assert!((38_000..40_000).contains(&at_activation), "{at_activation}");
    host.process(256, &[], &[], None);
    let tail = host.tail().expect("tail extension");
    // Default release 400 ms: about 2 × 19 200 samples.
    assert!((38_000..40_000).contains(&tail), "{tail}");
    // A longer release lengthens the tail, and the host is told (CLAP tail.changed).
    let before = host.host_calls().tail_changed;
    host.process(256, &[], &[TestEvent::param(0, param::RELEASE, 0.9)], None);
    host.process(256, &[], &[], None);
    assert!(host.tail().unwrap() > tail);
    assert_eq!(host.host_calls().tail_changed, before + 1);
    // Unchanged: no more notifications.
    host.process(256, &[], &[], None);
    assert_eq!(host.host_calls().tail_changed, before + 1);
}

#[test]
fn factory_presets_are_discoverable_and_load_through_clap() {
    use nova::plugin::testing::clap_sys::factory::preset_discovery::{
        CLAP_PRESET_DISCOVERY_IS_FACTORY_CONTENT, CLAP_PRESET_DISCOVERY_LOCATION_PLUGIN,
    };
    let mut host = host(512);
    let (locations, presets) = host.discover_presets();
    // The factory presets inside the plugin come first.
    assert_eq!(
        locations[0],
        (
            CLAP_PRESET_DISCOVERY_LOCATION_PLUGIN,
            CLAP_PRESET_DISCOVERY_IS_FACTORY_CONTENT,
            None
        )
    );
    let names: Vec<&str> = presets.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["Warm Pad", "Pluck", "Sub Bass"]);
    assert_eq!(presets[0].load_key, "01-warm-pad");
    assert_eq!(presets[0].plugin_ids, ["com.freqlab.nova-synth"]);
    // The category, then the preset's tags.
    assert_eq!(
        presets[0].features,
        ["pad", "Warm", "Analog", "Slow Attack"]
    );
    assert_eq!(presets[0].creators, ["Freqlab"], "the vendor by default");
    assert_eq!(presets[0].description, "Slow saw pad with a soft filter");

    // A note sounding before the load stops (state_loaded); the values change.
    host.process(256, &[], &[TestEvent::note_on(0, 60, 1.0, -1)], None);
    assert!(host.load_preset("03-sub-bass"));
    let state = String::from_utf8(host.save_state()).unwrap();
    assert!(
        state.contains("\"voices\":1.0") && state.contains("\"cutoff\":600.0"),
        "{state}"
    );
    assert!(
        state.contains("\"preset\":\"03-sub-bass\""),
        "the editor state names the preset"
    );
    assert_eq!(peak(&host.process(512, &[], &[], None)), 0.0);
    // Parameters the preset doesn't set go back to their defaults.
    assert!(host.load_preset("02-pluck"));
    let state = String::from_utf8(host.save_state()).unwrap();
    assert!(
        state.contains("\"voices\":8.0"),
        "voices back to its default: {state}"
    );
    assert!(!host.load_preset("no-such-preset"));
}

#[test]
fn polyphonic_modulation_reaches_only_its_voice_and_voice_info_is_reported() {
    use nova::plugin::testing::clap_sys::ext::params::CLAP_PARAM_IS_MODULATABLE_PER_NOTE_ID;
    use nova::plugin::testing::clap_sys::ext::voice_info::CLAP_VOICE_INFO_SUPPORTS_OVERLAPPING_NOTES;
    let mut host = host(512);
    assert!(host.param_flags(param::CUTOFF).unwrap() & CLAP_PARAM_IS_MODULATABLE_PER_NOTE_ID != 0);
    // Capacity until the DSP reports its count; then the voices parameter (default 8).
    assert_eq!(
        host.voice_info(),
        Some((16, 16, CLAP_VOICE_INFO_SUPPORTS_OVERLAPPING_NOTES))
    );
    host.process(256, &[], &[], None);
    assert_eq!(
        host.voice_info(),
        Some((8, 16, CLAP_VOICE_INFO_SUPPORTS_OVERLAPPING_NOTES)),
        "8 voices allowed of 16"
    );
    // Two saw notes with a dark filter; open the filter for note 2 only.
    let dark = [
        TestEvent::param(0, param::WAVE, 1.0),
        TestEvent::param(0, param::CUTOFF, 0.1),
    ];
    let level = |host: &mut ClapTestHost, events: &[TestEvent]| {
        let out = host.process(4096, &[], events, None);
        out.audio[0][2048..].iter().map(|s| s * s).sum::<f32>()
    };
    let mut reference = self::host(4096);
    let base = level(
        &mut reference,
        &[
            dark[0],
            dark[1],
            TestEvent::note_on(0, 48, 1.0, 1),
            TestEvent::note_on(0, 60, 1.0, 2),
        ],
    );
    let mut modulated = self::host(4096);
    let energy = level(
        &mut modulated,
        &[
            dark[0],
            dark[1],
            TestEvent::note_on(0, 48, 1.0, 1),
            TestEvent::note_on(0, 60, 1.0, 2),
            TestEvent::ParamMod {
                time: 0,
                param_id: param::CUTOFF,
                amount: 0.8,
                note_id: 2,
                key: 60,
            },
        ],
    );
    assert!(
        energy > base * 1.5,
        "note 2's filter opened: {energy} vs {base}"
    );
    let _ = host;
}

#[test]
fn per_voice_modulation_in_a_zero_frame_call_reaches_the_voice() {
    let dark = [
        TestEvent::param(0, param::WAVE, 1.0),
        TestEvent::param(0, param::CUTOFF, 0.1),
    ];
    let notes = [
        TestEvent::note_on(0, 48, 1.0, 1),
        TestEvent::note_on(0, 60, 1.0, 2),
    ];
    let modulation = TestEvent::ParamMod {
        time: 0,
        param_id: param::CUTOFF,
        amount: 0.8,
        note_id: 2,
        key: 60,
    };
    let level = |host: &mut ClapTestHost, flush: &[TestEvent]| {
        host.process(16, &[], &[dark[0], dark[1], notes[0], notes[1]], None);
        // The host flushes the modulation in a zero-length call.
        host.process(0, &[], flush, None);
        let out = host.process(4096, &[], &[], None);
        out.audio[0][2048..].iter().map(|s| s * s).sum::<f32>()
    };
    let base = level(&mut host(4096), &[]);
    let energy = level(&mut host(4096), &[modulation]);
    assert!(
        energy > base * 1.5,
        "note 2's filter opened: {energy} vs {base}"
    );
}

#[test]
fn remote_control_pages_list_the_parameters() {
    let host = host(512);
    let pages = host.remote_controls();
    assert_eq!(pages.len(), 2);
    assert_eq!(pages[0].0, "Tone");
    assert_eq!(pages[0].1[6], param::VOICES);
    assert_eq!(pages[1].0, "Envelope");
    assert_eq!(
        &pages[1].1[..4],
        &[param::ATTACK, param::DECAY, param::SUSTAIN, param::RELEASE]
    );
    assert_eq!(
        pages[1].1[4],
        nova::plugin::testing::clap_sys::id::CLAP_INVALID_ID,
        "an empty slot names no parameter"
    );
}

/// Zero crossings over the second half of the block, a proxy for pitch.
fn crossings(output: &TestOutput) -> usize {
    let left = &output.audio[0][output.audio[0].len() / 2..];
    left.windows(2)
        .filter(|pair| (pair[0] < 0.0) != (pair[1] < 0.0))
        .count()
}

fn sine_note(host: &mut ClapTestHost, extra: &[TestEvent]) -> usize {
    let mut events = vec![
        TestEvent::param(0, param::WAVE, 0.0),
        TestEvent::param(0, param::CUTOFF, 1.0),
        TestEvent::note_on(0, 57, 1.0, 1),
    ];
    events.extend_from_slice(extra);
    crossings(&host.process(8192, &[], &events, None))
}

#[test]
fn a_clap_tuning_expression_bends_only_its_note() {
    use nova::plugin::testing::clap_sys::events::CLAP_NOTE_EXPRESSION_TUNING;
    let plain = sine_note(&mut host(8192), &[]);
    let up = sine_note(
        &mut host(8192),
        &[TestEvent::NoteExpression {
            time: 0,
            expression: CLAP_NOTE_EXPRESSION_TUNING,
            note_id: 1,
            key: 57,
            value: 12.0,
        }],
    );
    // An octave up doubles the crossings (within a couple for phase).
    assert!(up.abs_diff(plain * 2) <= 2, "{plain} -> {up}");
    // Aimed at another note: no change.
    let other = sine_note(
        &mut host(8192),
        &[TestEvent::NoteExpression {
            time: 0,
            expression: CLAP_NOTE_EXPRESSION_TUNING,
            note_id: 99,
            key: -1,
            value: 12.0,
        }],
    );
    assert!(other.abs_diff(plain) <= 2, "{plain} vs {other}");
}

#[test]
fn mpe_member_channel_bend_moves_its_note_and_note_names_are_absent() {
    let plain = sine_note(&mut host(8192), &[]);
    // MIDI note on channel 2 (a member), then +0.25 of a 48-semitone range = +12.
    let mut host = host(8192);
    let bend_14bit: u16 = 8192 + 2048;
    let events = [
        TestEvent::param(0, param::WAVE, 0.0),
        TestEvent::param(0, param::CUTOFF, 1.0),
        TestEvent::Midi {
            time: 0,
            data: [0xE1, (bend_14bit & 0x7f) as u8, (bend_14bit >> 7) as u8],
        },
        TestEvent::Midi {
            time: 0,
            data: [0x91, 57, 127],
        },
    ];
    let bent = crossings(&host.process(8192, &[], &events, None));
    assert!(bent.abs_diff(plain * 2) <= 2, "{plain} -> {bent}");
    assert!(host.note_names().is_empty());
}

#[test]
fn a_note_off_at_the_block_end_is_not_lost() {
    let mut host = host(512);
    host.process(256, &[], &[TestEvent::note_on(0, 60, 1.0, 1)], None);
    // Out of spec but seen in hosts: time == frames.
    host.process(256, &[], &[TestEvent::note_off(256, 60, 1)], None);
    let ends = note_ends_within(&mut host, 400);
    assert!(
        ends.iter().any(|&(_, key, id)| key == 60 && id == 1),
        "the voice was released and ended: {ends:?}"
    );
}

#[test]
fn host_flags_say_which_parameters_step_list_and_group() {
    use nova::plugin::testing::clap_sys::ext::params::{CLAP_PARAM_IS_ENUM, CLAP_PARAM_IS_STEPPED};
    let host = host(512);
    // A choice: stepped over its indices and listed (VST3 kIsList, AU indexed names), in
    // its group's module (VST3 unit, AU clump).
    let wave = host.param_info(param::WAVE).unwrap();
    assert_ne!(wave.flags & CLAP_PARAM_IS_STEPPED, 0);
    assert_ne!(wave.flags & CLAP_PARAM_IS_ENUM, 0);
    assert_eq!((wave.min, wave.max, wave.default), (0.0, 2.0, 1.0));
    assert_eq!(wave.module, "Oscillator");
    // An int: stepped over its plain range, not a list.
    let voices = host.param_info(param::VOICES).unwrap();
    assert_ne!(voices.flags & CLAP_PARAM_IS_STEPPED, 0);
    assert_eq!(voices.flags & CLAP_PARAM_IS_ENUM, 0);
    assert_eq!((voices.min, voices.max), (1.0, 16.0));
    assert_eq!(voices.module, "", "no group, no module");
    // A float: continuous over 0..1 (the taper lives in the plugin).
    let cutoff = host.param_info(param::CUTOFF).unwrap();
    assert_eq!(
        cutoff.flags & (CLAP_PARAM_IS_STEPPED | CLAP_PARAM_IS_ENUM),
        0
    );
    assert_eq!((cutoff.min, cutoff.max), (0.0, 1.0));
    assert_eq!(cutoff.module, "Filter");
}

#[test]
fn a_mapped_controller_moves_its_parameter_and_tells_the_host() {
    let mut host = host(256);
    // plugin.toml maps CC 71 to the resonance, on every channel.
    let cc = |value: u8| TestEvent::Midi {
        time: 10,
        data: [0xb3, 71, value],
    };
    let out = host.process(256, &[], &[cc(127)], None);
    let sent: Vec<_> = out
        .params
        .iter()
        .filter(|(id, _)| *id == param::RESONANCE)
        .collect();
    assert_eq!(sent.len(), 1, "{:?}", out.params);
    assert!(
        out.midi.iter().all(|(_, data)| data[1] != 71),
        "taken, not passed on"
    );
    let out = host.process(256, &[], &[cc(0)], None);
    let low = out
        .params
        .iter()
        .find(|(id, _)| *id == param::RESONANCE)
        .unwrap()
        .1;
    assert!(low < sent[0].1, "{low} after {}", sent[0].1);
}
