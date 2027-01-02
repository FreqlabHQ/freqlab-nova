//! Buses: audio and event buses on each side, switching them on and off, and speaker
//! arrangements.

use nova_speakers::vst3::{self as speakers, SpeakerArrangement};

use super::*;
use crate::extensions::{PortLayout, PortRequest, PortShape, PortShapes, check_requests};

/// An audio or event bus of a VST3 plugin. For an event bus `channels` is its MIDI
/// channel count.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Vst3Bus {
    /// Channel count (MIDI channels for an event bus).
    pub channels: u32,
    /// Display name.
    pub name: String,
    /// Whether it is a main bus (`kMain`) rather than an auxiliary one.
    pub is_main: bool,
    /// Whether the plugin wants it on by default (`BusInfo::kDefaultActive`).
    pub default_active: bool,
    /// Whether the next activation switches it on (all buses are, unless
    /// [`Vst3Instance::set_bus_active`] said otherwise).
    pub active: bool,
}

impl Vst3Instance {
    fn bus_list(&self, media: i32, input: bool) -> Vec<Vst3Bus> {
        let direction = i32::from(!input);
        // SAFETY: a live plugin.
        let count = unsafe { nova_vst3_bus_count(self.raw(), media, direction) };
        // No more than a host could route, whatever the plugin counts; activation refuses
        // a plugin that reports more.
        (0..count.min(MAX_PORTS as i32))
            .filter_map(|index| {
                // SAFETY: plain data for the shim to fill.
                let mut info: NovaVst3BusInfo = unsafe { std::mem::zeroed() };
                // SAFETY: a live plugin on the main thread; `info` is a local the shim fills during
                // the call.
                unsafe { nova_vst3_bus_info(self.raw(), media, direction, index, &mut info) }.then(
                    || Vst3Bus {
                        channels: info.channels.max(0) as u32,
                        name: fixed_utf16(&info.name),
                        is_main: info.is_main,
                        default_active: info.default_active,
                        active: info.active,
                    },
                )
            })
            .collect()
    }

    /// Audio buses on one side.
    pub fn buses(&self, input: bool) -> Vec<Vst3Bus> {
        self.bus_list(0, input)
    }

    /// The event buses each way and their note dialects: VST3's notes are CLAP's (note
    /// IDs and per-note expressions), and MIDI 1.0 reaches it too (controllers through
    /// `IMidiMapping`). MIDI 2.0 is the host's to translate.
    pub fn note_ports(&self) -> crate::NotePorts {
        use clap_sys::ext::note_ports::{CLAP_NOTE_DIALECT_CLAP, CLAP_NOTE_DIALECT_MIDI};
        let dialects = |buses: u32| {
            if buses > 0 {
                CLAP_NOTE_DIALECT_CLAP | CLAP_NOTE_DIALECT_MIDI
            } else {
                0
            }
        };
        let (inputs, outputs) = (
            self.event_buses(true).len() as u32,
            self.event_buses(false).len() as u32,
        );
        crate::NotePorts {
            inputs,
            outputs,
            dialects_in: dialects(inputs),
            dialects_out: dialects(outputs),
        }
    }

    /// Event (MIDI) buses on one side.
    pub fn event_buses(&self, input: bool) -> Vec<Vst3Bus> {
        self.bus_list(1, input)
    }

    /// Channels of every audio bus on one side, switched off or not.
    pub fn bus_channels(&self, input: bool) -> Vec<u32> {
        self.buses(input).iter().map(|bus| bus.channels).collect()
    }

    /// [`bus_channels`](Self::bus_channels) for an activation: refused when the plugin
    /// reports more buses or channels than a host could route (the processor allocates a
    /// buffer for each).
    pub(super) fn checked_bus_channels(&self, input: bool) -> Result<Vec<u32>, HostError> {
        // SAFETY: a live plugin.
        let count = unsafe { nova_vst3_bus_count(self.raw(), 0, i32::from(!input)) };
        limits::check_port_count(input, count.max(0) as u32)?;
        let channels = self.bus_channels(input);
        limits::check_ports(input, &channels)?;
        Ok(channels)
    }

    /// Channels of each audio bus as the processor has them: 0 for a bus switched off.
    pub fn active_bus_channels(&self, input: bool) -> Vec<u32> {
        self.buses(input)
            .iter()
            .map(|bus| if bus.active { bus.channels } else { 0 })
            .collect()
    }

    pub(super) fn event_buses_count(&self, input: bool) -> u32 {
        // SAFETY: a live plugin.
        unsafe { nova_vst3_bus_count(self.raw(), 1, i32::from(!input)) }.max(0) as u32
    }

    /// Switches an audio bus on or off for the next activation (inactive only). The
    /// processor's channel list skips a bus switched off; the plugin sees it with its
    /// channel count and buffers of its own (silent inputs flagged silent, discarded
    /// outputs).
    ///
    /// # Errors
    ///
    /// [`HostError::Active`] if the plugin is active; [`HostError::InvalidArgument`] if
    /// it has no such bus.
    pub fn set_bus_active(&mut self, input: bool, bus: u32, active: bool) -> Result<(), HostError> {
        self.set_bus_state(0, input, bus, active)
    }

    /// Switches an event bus on or off for the next activation (inactive only).
    ///
    /// # Errors
    ///
    /// As [`set_bus_active`](Self::set_bus_active).
    pub fn set_event_bus_active(
        &mut self,
        input: bool,
        bus: u32,
        active: bool,
    ) -> Result<(), HostError> {
        self.set_bus_state(1, input, bus, active)
    }

    /// Switches every audio bus to what the plugin wants by default (`kDefaultActive`), as
    /// a host showing a plugin's default layout does.
    ///
    /// # Errors
    ///
    /// As [`set_bus_active`](Self::set_bus_active), for the first bus that fails.
    pub fn use_default_bus_activation(&mut self) -> Result<(), HostError> {
        for input in [true, false] {
            for (index, bus) in self.buses(input).into_iter().enumerate() {
                self.set_bus_active(input, index as u32, bus.default_active)?;
            }
        }
        Ok(())
    }

    fn set_bus_state(
        &mut self,
        media: i32,
        input: bool,
        bus: u32,
        active: bool,
    ) -> Result<(), HostError> {
        if self.is_active() {
            return Err(HostError::Active);
        }
        // SAFETY: an inactive plugin.
        if unsafe {
            nova_vst3_set_bus_active(self.raw(), media, i32::from(!input), bus as i32, active)
        } {
            Ok(())
        } else {
            Err(HostError::InvalidArgument(format!("no bus {bus}")))
        }
    }

    /// The speaker arrangement (VST3 `SpeakerArrangement` bits) of a bus.
    pub fn bus_arrangement(&self, input: bool, bus: u32) -> Option<u64> {
        let mut arrangement = 0;
        // SAFETY: a live plugin.
        unsafe {
            nova_vst3_get_arrangement(self.raw(), i32::from(!input), bus as i32, &mut arrangement)
        }
        .then_some(arrangement)
    }

    /// Asks for speaker arrangements on every bus (inactive only).
    /// `0b11` is stereo, `0b100` mono, `0x3F` 5.1.
    ///
    /// # Errors
    ///
    /// [`HostError::Active`] if the plugin is active; [`HostError::Refused`] if it
    /// refuses the arrangements.
    pub fn set_bus_arrangements(
        &mut self,
        inputs: &[u64],
        outputs: &[u64],
    ) -> Result<(), HostError> {
        if self.is_active() {
            return Err(HostError::Active);
        }
        // SAFETY: valid arrays of the given lengths.
        let ok = unsafe {
            nova_vst3_set_arrangements(
                self.raw(),
                inputs.as_ptr(),
                inputs.len() as i32,
                outputs.as_ptr(),
                outputs.len() as i32,
            )
        };
        accepted(ok, "setBusArrangements")
    }

    /// Asks for port layouts as speaker arrangements, all or none (inactive only); buses
    /// not named keep their arrangement. VST3 orders a bus's channels by speaker, so a
    /// surround map out of that order can't be asked for.
    ///
    /// # Errors
    ///
    /// - [`HostError::Active`] if the plugin is active.
    /// - [`HostError::InvalidArgument`] for a bus it doesn't have, two requests for one
    ///   bus, a channel count the layout can't have, or a layout VST3 can't express (a
    ///   channel map out of speaker order, ambisonics other than ACN/SN3D, more than 64
    ///   channels).
    /// - [`HostError::Refused`] if it refuses the arrangements; its buses are then as they
    ///   were.
    pub fn configure_ports(&mut self, requests: &[PortRequest]) -> Result<(), HostError> {
        if self.is_active() {
            return Err(HostError::Active);
        }
        check_requests(requests)?;
        let before = [true, false].map(|input| self.arrangements(input));
        let [mut inputs, mut outputs] = before.clone();
        for request in requests {
            let side = if request.is_input {
                &mut inputs
            } else {
                &mut outputs
            };
            let bus = side.get_mut(request.port_index as usize).ok_or_else(|| {
                HostError::InvalidArgument(format!(
                    "no {} bus {}",
                    if request.is_input { "input" } else { "output" },
                    request.port_index
                ))
            })?;
            *bus = arrangement_for(request)?;
        }
        let applied = self.set_bus_arrangements(&inputs, &outputs);
        if applied.is_err() {
            // A plugin that refuses may have switched to arrangements of its own choosing
            // (VST3 lets it, for the host to read back): put back what it had.
            let [inputs, outputs] = &before;
            if self.set_bus_arrangements(inputs, outputs).is_err() {
                log::warn!(
                    target: "nova_plugin_host::vst3",
                    "{}: refused its own speaker arrangements back",
                    self.info().name
                );
            }
        }
        applied
    }

    /// Every audio bus's shape, from its speaker arrangement.
    pub fn port_shapes(&self) -> PortShapes {
        let side = |input| {
            self.buses(input)
                .iter()
                .enumerate()
                .map(|(index, bus)| {
                    let arrangement =
                        self.bus_arrangement(input, index as u32)
                            .filter(|&arrangement| {
                                speakers::channel_count(arrangement) == bus.channels
                            });
                    PortShape {
                        channels: bus.channels,
                        layout: arrangement.map_or(PortLayout::Channels, layout_of),
                    }
                })
                .collect()
        };
        PortShapes {
            inputs: side(true),
            outputs: side(false),
        }
    }

    /// Each audio bus's arrangement on one side: what the plugin says, or the usual one
    /// for the bus's channel count when it won't.
    fn arrangements(&self, input: bool) -> Vec<SpeakerArrangement> {
        self.buses(input)
            .iter()
            .enumerate()
            .map(|(index, bus)| {
                self.bus_arrangement(input, index as u32)
                    .unwrap_or_else(|| speakers::arrangement_for_channels(bus.channels))
            })
            .collect()
    }
}

/// The speaker arrangement a request asks for: VST3's mono and stereo, a surround map in
/// speaker order, an ACN order, or the usual arrangement for a channel count.
pub(super) fn arrangement_for(request: &PortRequest) -> Result<SpeakerArrangement, HostError> {
    let refused = |why: &str| {
        HostError::InvalidArgument(format!(
            "{} port {}: {why}",
            if request.is_input { "input" } else { "output" },
            request.port_index
        ))
    };
    match &request.layout {
        PortLayout::Mono => Ok(speakers::MONO),
        PortLayout::Stereo => Ok(speakers::STEREO),
        PortLayout::Channels => match speakers::arrangement_for_channels(request.channels) {
            speakers::EMPTY => Err(refused("VST3 buses have at most 64 channels")),
            arrangement => Ok(arrangement),
        },
        PortLayout::Surround(map) => speakers::arrangement_from_map(map).ok_or_else(|| {
            refused("VST3 orders a bus's channels by speaker, and this map isn't in that order")
        }),
        layout @ PortLayout::Ambisonic { .. } => {
            if layout.ambisonic_config() != Some(nova_speakers::AmbisonicConfig::ACN_SN3D) {
                return Err(refused("VST3 ambisonics are ACN ordered, SN3D normalised"));
            }
            speakers::ambisonic_arrangement(request.channels)
                .ok_or_else(|| refused("VST3 has ambisonic orders 1 to 7"))
        }
    }
}

/// What a speaker arrangement is: mono, stereo, ambisonic (ACN/SN3D), a surround map, or
/// just channels when a speaker has no position.
pub(super) fn layout_of(arrangement: SpeakerArrangement) -> PortLayout {
    match arrangement {
        speakers::MONO => PortLayout::Mono,
        speakers::STEREO => PortLayout::Stereo,
        _ if speakers::is_ambisonic(arrangement) => {
            PortLayout::ambisonic(nova_speakers::AmbisonicConfig::ACN_SN3D)
        }
        _ => speakers::channel_map(arrangement).map_or(PortLayout::Channels, PortLayout::Surround),
    }
}
