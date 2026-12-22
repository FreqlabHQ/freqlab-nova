use nova_plugin_api::{AudioPortFlags, AudioPortInfo};

use super::*;

/// A plugin's fixed ports: `(name, channels, main)` per direction.
struct Ports {
    inputs: Vec<(&'static str, u32, bool)>,
    outputs: Vec<(&'static str, u32, bool)>,
}

impl PluginAudioPortsExtension for Ports {
    fn audio_port_count(&self, is_input: bool) -> u32 {
        if is_input {
            self.inputs.len() as u32
        } else {
            self.outputs.len() as u32
        }
    }

    fn audio_port_info(&self, index: u32, is_input: bool) -> Option<AudioPortInfo> {
        let ports = if is_input {
            &self.inputs
        } else {
            &self.outputs
        };
        let &(name, channel_count, is_main) = ports.get(index as usize)?;
        Some(AudioPortInfo {
            id: index,
            name: name.to_owned(),
            flags: AudioPortFlags {
                is_main,
                ..AudioPortFlags::default()
            },
            channel_count,
            port_type: AudioPortType::Unspecified,
            in_place_pair: None,
            default_active: true,
        })
    }
}

fn sources(ports: Option<Ports>, effect: bool) -> PortSources {
    PortSources {
        ports: ports.map(|ports| Arc::new(ports) as Arc<dyn PluginAudioPortsExtension>),
        configurable: None,
        surround: None,
        bus_sets: None,
        effect,
        label: "test",
    }
}

fn pairs(buses: &mut Buses) -> Vec<(i16, i16)> {
    buses
        .channel_info()
        .iter()
        .map(|info| (info.inChannels, info.outChannels))
        .collect()
}

/// Float64 mono without the non-interleaved flag, which [`is_float`] takes.
fn interleaved_mono_float64() -> AudioStreamBasicDescription {
    AudioStreamBasicDescription {
        mFormatFlags: kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked,
        mBytesPerPacket: 8,
        mBytesPerFrame: 8,
        mBitsPerChannel: 64,
        ..float32_format(48_000.0, 1)
    }
}

#[test]
fn the_unit_renders_float_samples_that_are_non_interleaved_or_mono() {
    assert!(is_float(&float32_format(48_000.0, 2)));
    assert!(is_float(&interleaved_mono_float64()));

    let mut interleaved_stereo = float32_format(48_000.0, 2);
    interleaved_stereo.mFormatFlags &= !kAudioFormatFlagIsNonInterleaved;
    interleaved_stereo.mBytesPerFrame = 8;
    interleaved_stereo.mBytesPerPacket = 8;
    assert!(is_sane(&interleaved_stereo));
    assert!(!is_float(&interleaved_stereo));

    let mut integer = float32_format(48_000.0, 2);
    integer.mFormatFlags &= !kAudioFormatFlagIsFloat;
    assert!(!is_float(&integer));

    let mut big_endian = float32_format(48_000.0, 2);
    big_endian.mFormatFlags |= kAudioFormatFlagIsBigEndian;
    assert!(!is_float(&big_endian));
}

#[test]
fn a_format_with_an_absurd_field_is_not_sane() {
    assert!(is_sane(&float32_format(44_100.0, 2)));
    assert!(!is_sane(&float32_format(44_100.0, 0)));
    assert!(!is_sane(&float32_format(44_100.0, 1025)));
    assert!(!is_sane(&float32_format(3e6, 2)));
    let mut packets = float32_format(44_100.0, 2);
    packets.mBytesPerPacket = 8;
    assert!(!is_sane(&packets), "linear PCM has one frame per packet");
}

#[test]
fn formats_are_the_same_only_field_for_field() {
    let format = float32_format(48_000.0, 2);
    assert!(same_format(&format, &float32_format(48_000.0, 2)));
    assert!(!same_format(&format, &float32_format(44_100.0, 2)));
    assert!(!same_format(&format, &float32_format(48_000.0, 1)));
}

#[test]
fn a_new_width_keeps_the_sample_size_and_is_never_interleaved() {
    let mut element = Element::new();
    element.set_format(interleaved_mono_float64());
    element.set_channels(2);
    assert!(is_float(&element.format), "a format the unit renders");
    assert_eq!(element.channels(), 2);
    assert_eq!(sample_bytes(&element.format), 8);
    assert_eq!(element.format.mBytesPerFrame, 8);
    assert_eq!(element.format.mBytesPerPacket, 8);
    assert_ne!(
        element.format.mFormatFlags & kAudioFormatFlagIsNonInterleaved,
        0
    );

    let mut element = Element::new();
    element.set_channels(6);
    assert!(same_format(
        &element.format,
        &float32_format(DEFAULT_SAMPLE_RATE, 6)
    ));
}

#[test]
fn elements_take_their_ports_names_and_widths() {
    let ports = Ports {
        inputs: vec![("In", 2, true), ("Sidechain", 1, false)],
        outputs: vec![("Out", 2, true)],
    };
    let mut buses = Buses::new(&sources(Some(ports), true));
    let widths = |elements: &[Element]| elements.iter().map(Element::channels).collect::<Vec<_>>();
    assert_eq!(widths(&buses.inputs), [2, 1]);
    assert_eq!(widths(&buses.outputs), [2]);
    let name = |element: &Element| element.name.as_ref().map(ToString::to_string);
    assert_eq!(name(&buses.inputs[1]).as_deref(), Some("Sidechain"));
    assert_eq!(name(&buses.outputs[0]).as_deref(), Some("Out"));
    assert!(!buses.is_effect_facade());
    // The main pair only: the side chain's width is no width of element 0.
    assert_eq!(pairs(&mut buses), [(2, 2)]);

    assert!(buses.valid_channels(true, 1, 1, false));
    assert!(!buses.valid_channels(true, 1, 2, false));
    assert!(!buses.valid_channels(true, 2, 2, false), "no such element");
}

#[test]
fn an_instruments_audio_input_is_element_0_in_the_channel_pairs() {
    // No main input: the first input is what a host sees as element 0, so the pairs say
    // its width rather than none (auval refuses a default format the pairs contradict).
    let ports = Ports {
        inputs: vec![("Audio In", 2, false)],
        outputs: vec![("Out", 2, true), ("Aux 1", 2, false)],
    };
    let mut buses = Buses::new(&sources(Some(ports), false));
    assert_eq!(pairs(&mut buses), [(2, 2)]);
    assert!(buses.input_ports[0].lead && !buses.output_ports[1].lead);
}

#[test]
fn a_plugin_without_ports_is_a_stereo_effect_or_gets_a_silent_output() {
    let mut effect = Buses::new(&sources(None, true));
    assert!(effect.is_effect_facade());
    assert_eq!((effect.inputs.len(), effect.outputs.len()), (1, 1));
    assert_eq!(pairs(&mut effect), [(2, 2)]);
    assert!(effect.valid_channels(true, 0, 2, false));
    assert!(!effect.valid_channels(true, 0, 1, false));
    assert!(!effect.valid_channels(false, 1, 2, false));

    // A note effect or an instrument without audio: one output, which AU requires.
    let mut silent = Buses::new(&sources(None, false));
    assert!(!silent.is_effect_facade());
    assert_eq!((silent.inputs.len(), silent.outputs.len()), (0, 1));
    assert!(pairs(&mut silent).is_empty());
    assert!(silent.valid_channels(false, 0, 1, false));
}

#[test]
fn one_sample_size_holds_for_the_unit_only_when_every_element_has_it() {
    let ports = Ports {
        inputs: vec![("In", 2, true)],
        outputs: vec![("Out", 2, true)],
    };
    let mut buses = Buses::new(&sources(Some(ports), true));
    assert_eq!(buses.sample_bytes(), Some(4));
    let double = AudioStreamBasicDescription {
        mBytesPerPacket: 8,
        mBytesPerFrame: 8,
        mBitsPerChannel: 64,
        ..float32_format(48_000.0, 2)
    };
    buses.inputs[0].set_format(double);
    assert_eq!(buses.sample_bytes(), None);
    buses.outputs[0].set_format(double);
    assert_eq!(buses.sample_bytes(), Some(8));
}
