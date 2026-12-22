//! The rack's buses: what plugin.toml declares, the layout the host chose for each, and
//! the rule a host's request is checked by.
//!
//! The main buses take the declared layouts (`[audio] layouts` or `configs`); with
//! [`RackAudio::any_pair`] the input and output each take any of them. An extra input bus
//! (a sidechain) takes any layout either main bus may have; an extra output bus keeps its
//! declared one. A side's buses add up to at most [`MAX_MATRIX_CHANNELS`], what the routing
//! matrix maps.

use nova_plugin_api::AudioPortConfigRequest;
use nova_plugin_api::layout::{
    AmbisonicConfig, BusDecl, BusDirection, ChannelLayout, IoConfig, LayoutKind,
};
use nova_plugin_host::{PortLayout, PortShape};

use super::RackKind;
use crate::matrix::MAX_MATRIX_CHANNELS;

/// The rack's buses as its plugin.toml declares them: the generated
/// `nova_generated::<plugin>::IO_CONFIGS` and `BUSES`.
#[derive(Debug, Clone, Copy)]
pub struct RackAudio {
    /// The main buses' configurations (input, output); the first is the default.
    pub configs: &'static [IoConfig],
    /// The buses besides the main ones, in declaration order.
    pub buses: &'static [BusDecl],
    /// Whether the main input and output each take any declared layout, rather than only
    /// the declared pairs: mono in with 5.1 out, 7.1.4 in with stereo out.
    pub any_pair: bool,
}

impl RackAudio {
    /// No audio: a note effect's rack.
    pub const NONE: Self = Self::new(&[], &[]);

    /// The declared configurations and buses, the main buses in the declared pairs.
    pub const fn new(configs: &'static [IoConfig], buses: &'static [BusDecl]) -> Self {
        Self {
            configs,
            buses,
            any_pair: false,
        }
    }

    /// The same, the main input and output each taking any declared layout.
    pub const fn with_any_pair(self) -> Self {
        Self {
            any_pair: true,
            ..self
        }
    }

    /// The declared main input layouts, then the output ones, each once.
    fn layouts(&self, input: bool, output: bool) -> Vec<&'static ChannelLayout> {
        let mut layouts: Vec<&'static ChannelLayout> = Vec::new();
        let inputs = self.configs.iter().filter_map(|config| config.input);
        let outputs = self.configs.iter().map(|config| config.output);
        let chosen = inputs.filter(|_| input).chain(outputs.filter(|_| output));
        for layout in chosen {
            if !layouts.iter().any(|known| known.name == layout.name) {
                layouts.push(layout);
            }
        }
        layouts
    }

    fn extra(&self, direction: BusDirection) -> impl Iterator<Item = &'static BusDecl> + '_ {
        self.buses
            .iter()
            .filter(move |bus| bus.direction == direction)
    }
}

/// The layout of each of the rack's buses, main first on each side.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RackLayout {
    pub(crate) inputs: Vec<&'static ChannelLayout>,
    pub(crate) outputs: Vec<&'static ChannelLayout>,
}

impl RackLayout {
    /// What a rack starts with: the first configuration's main buses and each extra bus's
    /// declared layout. A note effect has no buses.
    pub(crate) fn declared(kind: RackKind, audio: &RackAudio) -> Self {
        if kind == RackKind::NoteEffect {
            return Self {
                inputs: Vec::new(),
                outputs: Vec::new(),
            };
        }
        let config = audio.configs.first();
        let main_input = config
            .and_then(|config| config.input)
            .filter(|_| kind == RackKind::Effect);
        Self {
            inputs: main_input
                .into_iter()
                .chain(audio.extra(BusDirection::Input).map(|bus| bus.layout))
                .collect(),
            outputs: config
                .map(|config| config.output)
                .into_iter()
                .chain(audio.extra(BusDirection::Output).map(|bus| bus.layout))
                .collect(),
        }
    }

    /// Port `index` of a side: its layout, and the declared bus when it isn't a main bus.
    pub(crate) fn port(
        &self,
        kind: RackKind,
        audio: &RackAudio,
        is_input: bool,
        index: u32,
    ) -> Option<(&'static ChannelLayout, Option<&'static BusDecl>)> {
        let side = if is_input {
            &self.inputs
        } else {
            &self.outputs
        };
        let layout = *side.get(index as usize)?;
        let main = has_main(kind, audio, is_input);
        let bus = match index.checked_sub(u32::from(main)) {
            None => None,
            Some(extra) => Some(audio.extra(direction(is_input)).nth(extra as usize)?),
        };
        Some((layout, bus))
    }

    /// The names of a side's buses, main first: `Input` and `Output` for the main buses,
    /// the declared names for the rest.
    pub(crate) fn names(kind: RackKind, audio: &RackAudio, is_input: bool) -> Vec<&'static str> {
        let main =
            has_main(kind, audio, is_input).then_some(if is_input { "Input" } else { "Output" });
        main.into_iter()
            .chain(audio.extra(direction(is_input)).map(|bus| bus.name))
            .collect()
    }

    /// The layouts the requests ask for, all or none; ports not named keep theirs. `None`
    /// when a request names a port the rack doesn't have or a layout it doesn't take, or
    /// when a side would add up to more than [`MAX_MATRIX_CHANNELS`].
    pub(crate) fn requested(
        &self,
        kind: RackKind,
        audio: &RackAudio,
        requests: &[AudioPortConfigRequest],
    ) -> Option<Self> {
        let mut next = self.clone();
        let (mut main_input, mut main_output) = (None, None);
        let sidechain_layouts = audio.layouts(true, true);
        for request in requests {
            let index = request.port_index as usize;
            let main = has_main(kind, audio, request.is_input);
            if index == 0 && main {
                if request.is_input {
                    main_input = Some(request);
                } else {
                    main_output = Some(request);
                }
                continue;
            }
            let side = if request.is_input {
                &mut next.inputs
            } else {
                &mut next.outputs
            };
            let bus = side.get_mut(index)?;
            if request.is_input {
                *bus = ChannelLayout::best_for(sidechain_layouts.iter().copied(), request)?;
            } else if !bus.accepts(request) {
                return None;
            }
        }
        if main_input.is_some() || main_output.is_some() {
            let (input, output) = self.main_layouts(audio, main_input, main_output)?;
            if let Some(input) = input {
                *next.inputs.first_mut()? = input;
            }
            *next.outputs.first_mut()? = output;
        }
        let channels = |buses: &[&ChannelLayout]| buses.iter().map(|bus| bus.channels).sum::<u32>();
        let ceiling = MAX_MATRIX_CHANNELS as u32;
        (channels(&next.inputs) <= ceiling && channels(&next.outputs) <= ceiling).then_some(next)
    }

    /// The main buses' layouts for the requests: each side on its own with
    /// [`RackAudio::any_pair`], else a declared pair that fits both, keeping the side not
    /// asked about as it is when a pair allows.
    fn main_layouts(
        &self,
        audio: &RackAudio,
        input: Option<&AudioPortConfigRequest>,
        output: Option<&AudioPortConfigRequest>,
    ) -> Option<(Option<&'static ChannelLayout>, &'static ChannelLayout)> {
        let current_input = audio
            .configs
            .first()
            .and_then(|config| config.input)
            .and(self.inputs.first().copied());
        let current_output = *self.outputs.first()?;
        if audio.any_pair {
            let pick = |layouts: Vec<&'static ChannelLayout>, request: &AudioPortConfigRequest| {
                ChannelLayout::best_for(layouts, request)
            };
            let input = match input {
                Some(request) => Some(pick(audio.layouts(true, false), request)?),
                None => current_input,
            };
            let output = match output {
                Some(request) => pick(audio.layouts(false, true), request)?,
                None => current_output,
            };
            return Some((input, output));
        }
        let fits = |config: &&IoConfig| {
            input.is_none_or(|request| config.input.is_some_and(|layout| layout.accepts(request)))
                && output.is_none_or(|request| config.output.accepts(request))
        };
        // Pairs naming the requested speakers come before those that only accept them.
        let names = |config: &&IoConfig| {
            input.is_none_or(|request| {
                config
                    .input
                    .is_some_and(|layout| layout.names_speakers_of(request))
            }) && output.is_none_or(|request| config.output.names_speakers_of(request))
        };
        let keeps = |config: &&IoConfig| {
            (input.is_some() || config.input == current_input)
                && (output.is_some() || config.output == current_output)
        };
        let fitting: Vec<&IoConfig> = audio.configs.iter().filter(fits).collect();
        let named: Vec<&IoConfig> = fitting.iter().copied().filter(names).collect();
        let candidates = if named.is_empty() { fitting } else { named };
        let config = candidates
            .iter()
            .copied()
            .find(keeps)
            .or_else(|| candidates.first().copied())?;
        Some((config.input, config.output))
    }

    /// The buses as the slot and the routing see them.
    pub(crate) fn shapes(&self) -> (Vec<PortShape>, Vec<PortShape>) {
        let shapes = |buses: &[&ChannelLayout]| buses.iter().map(|bus| shape(bus)).collect();
        (shapes(&self.inputs), shapes(&self.outputs))
    }

    /// Every layout the rack's buses may take, for the surround extension's questions.
    pub(crate) fn every_layout(audio: &RackAudio) -> Vec<&'static ChannelLayout> {
        let mut layouts = audio.layouts(true, true);
        for bus in audio.buses {
            if !layouts.iter().any(|known| known.name == bus.layout.name) {
                layouts.push(bus.layout);
            }
        }
        layouts
    }
}

/// Whether bus 0 of a side is a main bus (the rest are extra buses): an instrument has no
/// main input, a note effect no buses.
pub(crate) fn has_main(kind: RackKind, audio: &RackAudio, is_input: bool) -> bool {
    let declared = !audio.configs.is_empty();
    match (kind, is_input) {
        (RackKind::NoteEffect, _) => false,
        (RackKind::Effect, true) => declared && audio.configs.iter().all(|c| c.input.is_some()),
        (RackKind::Instrument, true) => false,
        (_, false) => declared,
    }
}

fn direction(is_input: bool) -> BusDirection {
    if is_input {
        BusDirection::Input
    } else {
        BusDirection::Output
    }
}

/// A layout as a port shape: speakers, an ACN/SN3D ambisonic order, or a bare count.
pub(crate) fn shape(layout: &ChannelLayout) -> PortShape {
    let layout_of = match layout.kind {
        LayoutKind::Mono => PortLayout::Mono,
        LayoutKind::Stereo => PortLayout::Stereo,
        LayoutKind::Surround(positions) => PortLayout::Surround(positions.to_vec()),
        LayoutKind::Ambisonic(_) => PortLayout::ambisonic(AmbisonicConfig::ACN_SN3D),
        _ => PortLayout::Channels,
    };
    PortShape {
        channels: layout.channels,
        layout: layout_of,
    }
}

#[cfg(test)]
mod tests;
