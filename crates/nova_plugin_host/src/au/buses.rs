//! Buses: each side's channel counts, and port layouts as stream formats and channel
//! layouts.

use nova_speakers::au::{self as speakers, Layout};

use super::*;
use crate::extensions::{PortLayout, PortRequest, PortShape, PortShapes, check_requests};

impl AuInstance {
    /// Channels of each bus on one side, main first.
    pub fn bus_channels(&self, input: bool) -> Vec<u32> {
        let scope = if input {
            kAudioUnitScope_Input
        } else {
            kAudioUnitScope_Output
        };
        // No more than a host could route, whatever the unit counts; activation refuses a
        // unit that reports more.
        (0..self.element_count(scope).min(MAX_PORTS))
            .filter_map(|bus| {
                get::<AudioStreamBasicDescription>(
                    self.raw(),
                    kAudioUnitProperty_StreamFormat,
                    scope,
                    bus,
                )
                .map(|format| format.mChannelsPerFrame)
            })
            .collect()
    }

    /// Asks a bus for a channel count (inactive only).
    ///
    /// # Errors
    ///
    /// - [`HostError::Active`] if the unit is active.
    /// - [`HostError::InvalidArgument`] if it has no such bus.
    /// - [`HostError::Status`] if it refuses the stream format.
    pub fn set_bus_channels(
        &mut self,
        input: bool,
        bus: u32,
        channels: u32,
    ) -> Result<(), HostError> {
        if self.is_active() {
            return Err(HostError::Active);
        }
        let scope = if input {
            kAudioUnitScope_Input
        } else {
            kAudioUnitScope_Output
        };
        let mut format = get::<AudioStreamBasicDescription>(
            self.raw(),
            kAudioUnitProperty_StreamFormat,
            scope,
            bus,
        )
        .ok_or(HostError::InvalidArgument(format!("no bus {bus}")))?;
        format.mChannelsPerFrame = channels;
        status(
            "kAudioUnitProperty_StreamFormat",
            set(
                self.raw(),
                kAudioUnitProperty_StreamFormat,
                scope,
                bus,
                &format,
            ),
        )
    }

    /// Asks for port layouts, all or none (inactive only); buses not named keep theirs.
    /// Each named bus is given its channel count (its stream format) and its speakers in
    /// channel order (its channel layout: the tag of exactly that order where one exists,
    /// else the channels one by one). A unit that takes neither is offered the tags of the
    /// same speakers in other orders, as a host such as Logic sets them: the bus then has
    /// the speakers asked for in the tag's order, which [`port_shapes`](Self::port_shapes)
    /// reports. A unit that takes no channel layout at all is given the count alone for
    /// mono, stereo and plain channels.
    ///
    /// # Errors
    ///
    /// - [`HostError::Active`] if the unit is active.
    /// - [`HostError::InvalidArgument`] for a bus it doesn't have, two requests for one
    ///   bus, a channel count the layout can't have, or a layout an Audio Unit can't
    ///   express (ambisonics other than ACN with SN3D or N3D, or first-order B-format).
    /// - [`HostError::Status`] if it refuses a stream format or a layout, or takes no
    ///   layout for surround or ambisonics; its buses are then as they were.
    pub fn configure_ports(&mut self, requests: &[PortRequest]) -> Result<(), HostError> {
        if self.is_active() {
            return Err(HostError::Active);
        }
        check_requests(requests)?;
        let layouts = requests
            .iter()
            .map(channel_layouts_for)
            .collect::<Result<Vec<_>, HostError>>()?;
        let before = requests
            .iter()
            .map(|request| {
                self.bus_setting(request.is_input, request.port_index)
                    .ok_or_else(|| {
                        HostError::InvalidArgument(format!(
                            "no {} bus {}",
                            if request.is_input { "input" } else { "output" },
                            request.port_index
                        ))
                    })
            })
            .collect::<Result<Vec<_>, HostError>>()?;
        for (index, (request, layout)) in requests.iter().zip(&layouts).enumerate() {
            if let Err(error) = self.configure_bus(request, layout) {
                for setting in before[..=index].iter().rev() {
                    self.restore_bus(setting);
                }
                return Err(error);
            }
        }
        Ok(())
    }

    /// Sets a bus's channel count, then the first of `layouts` (in order of preference)
    /// the unit takes.
    fn configure_bus(
        &mut self,
        request: &PortRequest,
        layouts: &[Layout],
    ) -> Result<(), HostError> {
        self.set_bus_channels(request.is_input, request.port_index, request.channels)?;
        let mut code = 0;
        for layout in layouts {
            code = self.set_channel_layout(request.is_input, request.port_index, layout);
            if code == 0 || takes_no_layout(code) {
                break;
            }
        }
        if takes_no_layout(code) && matches!(request.layout, PortLayout::Mono | PortLayout::Stereo)
        {
            return Ok(());
        }
        status("kAudioUnitProperty_AudioChannelLayout", code)
    }

    fn bus_setting(&self, input: bool, bus: u32) -> Option<BusSetting> {
        Some(BusSetting {
            input,
            bus,
            format: get(
                self.raw(),
                kAudioUnitProperty_StreamFormat,
                scope(input),
                bus,
            )?,
            layout: self.channel_layout(input, bus),
        })
    }

    /// Puts a bus back as [`bus_setting`](Self::bus_setting) read it, after a refusal.
    /// Best effort: the refusal is the error reported.
    fn restore_bus(&mut self, setting: &BusSetting) {
        let scope = scope(setting.input);
        let mut code = set(
            self.raw(),
            kAudioUnitProperty_StreamFormat,
            scope,
            setting.bus,
            &setting.format,
        );
        if code == 0
            && let Some(layout) = &setting.layout
        {
            code = self.set_channel_layout(setting.input, setting.bus, layout);
        }
        if code != 0 {
            log::warn!(
                "{}: refused its own {} bus {} format back: {}",
                self.info.vendor_and_name().1,
                if setting.input { "input" } else { "output" },
                setting.bus,
                crate::os_status_text(code)
            );
        }
    }

    /// A bus's channel layout (`kAudioUnitProperty_AudioChannelLayout`), if the unit has
    /// one for it.
    fn channel_layout(&self, input: bool, bus: u32) -> Option<Layout> {
        let mut size = 0_u32;
        let mut writable = 0_u8;
        // SAFETY: a live unit; both out-parameters are locals.
        let code = unsafe {
            AudioUnitGetPropertyInfo(
                self.raw(),
                kAudioUnitProperty_AudioChannelLayout,
                scope(input),
                bus,
                &mut size,
                &mut writable,
            )
        };
        if code != 0 || size == 0 {
            return None;
        }
        // 4-byte aligned, as the layout's fields are.
        let mut storage = vec![0_u32; (size as usize).div_ceil(4)];
        // SAFETY: storage of at least `size` bytes.
        let code = unsafe {
            AudioUnitGetProperty(
                self.raw(),
                kAudioUnitProperty_AudioChannelLayout,
                scope(input),
                bus,
                storage.as_mut_ptr().cast(),
                &mut size,
            )
        };
        // SAFETY: the unit wrote `size` bytes (at most the storage's) of layout.
        (code == 0).then(|| unsafe { Layout::read(storage.as_ptr().cast(), size as usize) })?
    }

    fn set_channel_layout(&self, input: bool, bus: u32, layout: &Layout) -> OSStatus {
        let bytes = layout.bytes();
        // SAFETY: a live unit; the layout's bytes, alive for the call.
        unsafe {
            AudioUnitSetProperty(
                self.raw(),
                kAudioUnitProperty_AudioChannelLayout,
                scope(input),
                bus,
                bytes.as_ptr().cast(),
                bytes.len() as u32,
            )
        }
    }

    /// Every bus's shape: its stream format's channel count, and what its channel layout
    /// says they are. A bus without a layout of its count is mono or stereo by its count,
    /// as Audio Units take it, else plain channels.
    pub fn port_shapes(&self) -> PortShapes {
        let side = |input| {
            (0..self.element_count(scope(input)).min(MAX_PORTS))
                .filter_map(|bus| {
                    let format = get::<AudioStreamBasicDescription>(
                        self.raw(),
                        kAudioUnitProperty_StreamFormat,
                        scope(input),
                        bus,
                    )?;
                    let channels = format.mChannelsPerFrame;
                    let layout = self
                        .channel_layout(input, bus)
                        .filter(|layout| layout.channels() == channels);
                    Some(PortShape {
                        channels,
                        layout: port_layout_of(channels, layout.as_ref()),
                    })
                })
                .collect()
        };
        PortShapes {
            inputs: side(true),
            outputs: side(false),
        }
    }
}

/// A bus's stream format and channel layout, to put back after a refusal.
struct BusSetting {
    input: bool,
    bus: u32,
    format: AudioStreamBasicDescription,
    layout: Option<Layout>,
}

fn scope(input: bool) -> u32 {
    if input {
        kAudioUnitScope_Input
    } else {
        kAudioUnitScope_Output
    }
}

/// Whether a unit answered a channel layout with "no such property": the layout property
/// is optional, and a unit without it has its channels by count alone.
fn takes_no_layout(code: OSStatus) -> bool {
    code == kAudioUnitErr_InvalidProperty || code == kAudioUnitErr_PropertyNotWritable
}

/// The channel layouts that give a bus what a request asks for, in the order to try them:
/// mono, stereo, an HOA or B-format tag; for a surround map, its own order (the exact tag,
/// or channel descriptions), then every tag of its speakers in another order. None for a
/// count alone.
pub(super) fn channel_layouts_for(request: &PortRequest) -> Result<Vec<Layout>, HostError> {
    let refused = |why: &str| {
        HostError::InvalidArgument(format!(
            "{} port {}: {why}",
            if request.is_input { "input" } else { "output" },
            request.port_index
        ))
    };
    Ok(match &request.layout {
        PortLayout::Channels => Vec::new(),
        PortLayout::Mono => vec![Layout::of_tag(speakers::MONO)],
        PortLayout::Stereo => vec![Layout::of_tag(speakers::STEREO)],
        PortLayout::Surround(map) => {
            let exact = speakers::layout_for_map(map).ok_or_else(|| {
                refused("a channel map with a position CoreAudio has no label for")
            })?;
            let exact_tag = exact.tag;
            let others = speakers::tags_for_map(map)
                .into_iter()
                .filter(|&tag| tag != exact_tag)
                .map(Layout::of_tag);
            std::iter::once(exact).chain(others).collect()
        }
        layout @ PortLayout::Ambisonic { .. } => {
            let tag = layout.ambisonic_config().map_or(0, |config| {
                speakers::tag_for_ambisonic(config, request.channels)
            });
            if tag == 0 {
                return Err(refused(
                    "Audio Unit ambisonics are ACN with SN3D or N3D, or first-order B-format",
                ));
            }
            vec![Layout::of_tag(tag)]
        }
    })
}

/// What a bus of `channels` channels is, by its channel layout (`None` when it has none).
pub(super) fn port_layout_of(channels: u32, layout: Option<&Layout>) -> PortLayout {
    let Some(layout) = layout else {
        return match channels {
            1 => PortLayout::Mono,
            2 => PortLayout::Stereo,
            _ => PortLayout::Channels,
        };
    };
    match speakers::tag_of(layout) {
        speakers::MONO => PortLayout::Mono,
        speakers::STEREO => PortLayout::Stereo,
        tag => {
            if let Some(config) = speakers::ambisonic_of_tag(tag) {
                return PortLayout::ambisonic(config);
            }
            speakers::positions_of(layout)
                .filter(|map| map.len() == channels as usize)
                .map_or(PortLayout::Channels, PortLayout::Surround)
        }
    }
}
