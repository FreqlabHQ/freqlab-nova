//! The channels of the stem configuration the host instantiated: which AAX input feeds
//! each of the plug-in's input channels and which AAX output each of its output channels
//! writes (the main stems through the descriptor's channel maps, the side-chain, the aux
//! output stems after the main output's channels).

/// The channel count of an AAX stem format (its low 16 bits).
pub(crate) fn stem_channels(stem: u32) -> u32 {
    stem & 0xFFFF
}

/// Where one of the plug-in's input channels reads from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Source {
    /// An AAX input channel.
    Aax(u32),
    /// The side-chain input, when the host connects one.
    Sidechain,
    Silence,
}

/// Where one of the plug-in's output channels writes to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Sink {
    /// An AAX output channel (the main stem's, then each aux output's).
    Aax(u32),
    /// A buffer of the backend's own: AAX has nowhere to send it.
    Scratch,
}

/// The channel routing of the stem configuration the host instantiated.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Routing {
    /// Per input port, per channel.
    pub(crate) inputs: Vec<Vec<Source>>,
    /// Per output port, per channel.
    pub(crate) outputs: Vec<Vec<Sink>>,
    pub(crate) aax_inputs: u32,
    pub(crate) aax_outputs: u32,
    /// The AAX output channels no port of the plug-in writes, each with the AAX input it
    /// passes through: a note effect's, which has no audio, pass their input on; any other
    /// is silent.
    pub(crate) unwritten: Vec<(u32, Option<u32>)>,
}

impl Routing {
    /// The routing for the plug-in's ports (channel counts per port, the main ports
    /// first) in a stem configuration: `in_map[n]` / `out_map[n]` is the AAX channel of
    /// the plug-in's main-port channel `n` where the orders differ.
    pub(crate) fn new(
        input_ports: &[u32],
        output_ports: &[u32],
        stem: (u32, u32),
        maps: (Option<&[u8]>, Option<&[u8]>),
        sidechain_port: Option<u32>,
        aux_outputs: &[u32],
    ) -> Self {
        let aax_inputs = stem_channels(stem.0);
        let main_outputs = stem_channels(stem.1);
        let aax_index = |map: Option<&[u8]>, channel: u32| {
            map.and_then(|map| map.get(channel as usize))
                .map_or(channel, |&index| u32::from(index))
        };
        let inputs = input_ports
            .iter()
            .enumerate()
            .map(|(port, &channels)| {
                (0..channels)
                    .map(|channel| {
                        if sidechain_port == Some(port as u32) {
                            Source::Sidechain
                        } else if port == 0 && sidechain_port != Some(0) && aax_inputs > 0 {
                            let index = aax_index(maps.0, channel);
                            if index < aax_inputs {
                                Source::Aax(index)
                            } else {
                                Source::Silence
                            }
                        } else {
                            Source::Silence
                        }
                    })
                    .collect()
            })
            .collect();
        let mut aux_base = main_outputs;
        let outputs = output_ports
            .iter()
            .enumerate()
            .map(|(port, &channels)| {
                if port == 0 {
                    return (0..channels)
                        .map(|channel| {
                            let index = aax_index(maps.1, channel);
                            if index < main_outputs {
                                Sink::Aax(index)
                            } else {
                                Sink::Scratch
                            }
                        })
                        .collect();
                }
                // Aux output k is fed by the k-th extra output port, as wide as its stem.
                match aux_outputs.get(port - 1) {
                    Some(&width) => {
                        let base = aux_base;
                        aux_base += width;
                        (0..channels)
                            .map(|channel| {
                                if channel < width {
                                    Sink::Aax(base + channel)
                                } else {
                                    Sink::Scratch
                                }
                            })
                            .collect()
                    }
                    None => vec![Sink::Scratch; channels as usize],
                }
            })
            .collect::<Vec<Vec<Sink>>>();
        let passes_through = output_ports.is_empty();
        let unwritten = (0..aux_base)
            .filter(|&index| {
                !outputs
                    .iter()
                    .flatten()
                    .any(|sink| *sink == Sink::Aax(index))
            })
            .map(|index| {
                let source = passes_through && index < main_outputs.min(aax_inputs);
                (index, source.then_some(index))
            })
            .collect();
        Self {
            inputs,
            outputs,
            aax_inputs,
            aax_outputs: aux_base,
            unwritten,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Stem formats as routing reads them: the channel count in the low 16 bits. The upper
    // bits here are made up; the SDK's values come from the generated bindings.
    const MONO: u32 = (0x7F01 << 16) | 1;
    const STEREO: u32 = (0x7F02 << 16) | 2;
    const SIX: u32 = (0x7F06 << 16) | 6;

    #[test]
    fn an_effect_routes_its_main_ports_and_the_sidechain() {
        let routing = Routing::new(&[2, 1], &[2], (STEREO, STEREO), (None, None), Some(1), &[]);
        assert_eq!(routing.inputs[0], [Source::Aax(0), Source::Aax(1)]);
        assert_eq!(routing.inputs[1], [Source::Sidechain]);
        assert_eq!(routing.outputs[0], [Sink::Aax(0), Sink::Aax(1)]);
        assert_eq!((routing.aax_inputs, routing.aax_outputs), (2, 2));
    }

    #[test]
    fn surround_channels_follow_the_maps() {
        let map: [u8; 6] = [0, 2, 1, 5, 3, 4];
        let routing = Routing::new(&[6], &[6], (SIX, SIX), (Some(&map), Some(&map)), None, &[]);
        assert_eq!(routing.inputs[0][1], Source::Aax(2));
        assert_eq!(routing.outputs[0][3], Sink::Aax(5));
    }

    #[test]
    fn aux_outputs_follow_the_main_stem_and_wider_buses_are_scratch() {
        let routing = Routing::new(
            &[2],
            &[2, 2, 1, 6],
            (STEREO, STEREO),
            (None, None),
            None,
            &[2, 1],
        );
        assert_eq!(routing.outputs[1], [Sink::Aax(2), Sink::Aax(3)]);
        assert_eq!(routing.outputs[2], [Sink::Aax(4)]);
        assert!(routing.outputs[3].iter().all(|sink| *sink == Sink::Scratch));
        assert_eq!(routing.aax_outputs, 5);
    }

    #[test]
    fn a_plugin_without_audio_passes_the_stem_through() {
        // A note effect on a 5.1 track.
        let routing = Routing::new(&[], &[], (SIX, SIX), (None, None), None, &[]);
        assert!(routing.outputs.is_empty());
        assert_eq!(
            routing.unwritten,
            (0..6).map(|index| (index, Some(index))).collect::<Vec<_>>()
        );
    }

    #[test]
    fn channels_a_narrower_port_leaves_are_silent() {
        let routing = Routing::new(&[1], &[1], (STEREO, STEREO), (None, None), None, &[]);
        assert_eq!(routing.unwritten, [(1, None)]);
        let routing = Routing::new(&[2], &[2], (STEREO, STEREO), (None, None), None, &[]);
        assert!(routing.unwritten.is_empty());
    }

    #[test]
    fn a_mono_stem_feeds_a_stereo_port_one_channel() {
        let routing = Routing::new(&[2], &[2], (MONO, MONO), (None, None), None, &[]);
        assert_eq!(routing.inputs[0], [Source::Aax(0), Source::Silence]);
        assert_eq!(routing.outputs[0], [Sink::Aax(0), Sink::Scratch]);
    }
}
