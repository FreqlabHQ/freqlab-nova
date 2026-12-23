//! The unit's input and output elements (buses) and what the plugin's audio ports allow
//! on them: stream formats, names, channel layouts, the layouts probed through
//! configurable audio ports, bus sets, and the placeholder buses AU requires.
//!
//! The ports are read only while the unit is uninitialized (the plugin is inactive) and kept
//! here, so a host asking about formats or layouts while the unit renders is answered from
//! the snapshot (clap-wrapper's rule): hosts and auval ask while initialized, and the core
//! then refuses port queries that change things.

use std::sync::Arc;

use nova_plugin_api::layout::{AmbisonicConfig, SpeakerMask};
use nova_plugin_api::{
    AudioPortConfigRequest, AudioPortType, PluginAudioPortsConfigExtension,
    PluginAudioPortsExtension, PluginConfigurableAudioPortsExtension, PluginSurroundExtension,
};
use objc2_core_foundation::{CFRetained, CFString};

use crate::layouts::{self, Layout};
use crate::sys::*;

/// Sample rate of a new element, as `AUBase`'s.
pub const DEFAULT_SAMPLE_RATE: f64 = 44100.0;
/// Channels of the placeholder buses of a plugin with no audio ports.
const PLACEHOLDER_CHANNELS: u32 = 2;
/// The probe tries every pair of main-bus widths up to this.
const MAX_PROBED_CHANNELS: u32 = 8;
/// Then every wider one up to a bus's 64 channels, as same-width pairs: the named layouts'
/// widths (7.1.2 to 7.1.6, ambisonic orders 2 to 7) and any discrete width between them.
const WIDE_PROBED_CHANNELS: std::ops::RangeInclusive<u32> = MAX_PROBED_CHANNELS + 1..=64;

/// Canonical non-interleaved Float32 at `rate`, with `channels`.
pub fn float32_format(rate: f64, channels: u32) -> AudioStreamBasicDescription {
    AudioStreamBasicDescription {
        mSampleRate: rate,
        mFormatID: kAudioFormatLinearPCM,
        mFormatFlags: kAudioFormatFlagIsFloat
            | kAudioFormatFlagIsPacked
            | kAudioFormatFlagIsNonInterleaved,
        mBytesPerPacket: 4,
        mFramesPerPacket: 1,
        mBytesPerFrame: 4,
        mChannelsPerFrame: channels,
        mBitsPerChannel: 32,
        mReserved: 0,
    }
}

/// The size of one sample of a format the unit renders, 4 (Float32) or 8 (Float64).
pub fn sample_bytes(format: &AudioStreamBasicDescription) -> u32 {
    format.mBitsPerChannel / 8
}

/// `ASBD::MinimalSafetyCheck`: nothing absurd in any field.
pub fn is_sane(format: &AudioStreamBasicDescription) -> bool {
    (0.0..3e6).contains(&format.mSampleRate)
        && format.mBytesPerPacket < 1_000_000
        && format.mFramesPerPacket < 1_000_000
        && format.mBytesPerFrame < 1_000_000
        && (1..=1024).contains(&format.mChannelsPerFrame)
        && format.mBitsPerChannel <= 1024
        && format.mFormatID != 0
        && !(format.mFormatID == kAudioFormatLinearPCM
            && (format.mFramesPerPacket != 1 || format.mBytesPerPacket != format.mBytesPerFrame))
}

/// Native-endian Float32 or Float64, non-interleaved (or mono): the sample formats the unit
/// renders, as `AUBase::ValidFormat` checks them (AUBase takes Float32 only; Float64 goes
/// to plugins whose every port takes 64-bit samples, see `set_stream_format`).
pub fn is_float(format: &AudioStreamBasicDescription) -> bool {
    let interleaved = format.mFormatFlags & kAudioFormatFlagIsNonInterleaved == 0;
    format.mFormatID == kAudioFormatLinearPCM
        && format.mFramesPerPacket == 1
        && format.mBytesPerPacket == format.mBytesPerFrame
        && format.mFormatFlags & kAudioFormatFlagIsFloat != 0
        && (format.mChannelsPerFrame == 1 || !interleaved)
        && format.mFormatFlags & kAudioFormatFlagIsBigEndian == 0
        && matches!(format.mBitsPerChannel, 32 | 64)
        && format.mBytesPerFrame
            == if interleaved {
                format.mChannelsPerFrame
            } else {
                1
            } * sample_bytes(format)
}

/// Whether two formats are equal field for field (the rate compared bit for bit).
pub fn same_format(a: &AudioStreamBasicDescription, b: &AudioStreamBasicDescription) -> bool {
    a.mSampleRate.to_bits() == b.mSampleRate.to_bits()
        && a.mFormatID == b.mFormatID
        && a.mFormatFlags == b.mFormatFlags
        && a.mBytesPerPacket == b.mBytesPerPacket
        && a.mFramesPerPacket == b.mFramesPerPacket
        && a.mBytesPerFrame == b.mBytesPerFrame
        && a.mChannelsPerFrame == b.mChannelsPerFrame
        && a.mBitsPerChannel == b.mBitsPerChannel
        && a.mReserved == b.mReserved
}

/// One input or output element (bus) as the host sees it.
#[derive(Debug)]
pub struct Element {
    /// The stream format the host set, or the default Float32 stereo at 44.1 kHz.
    pub format: AudioStreamBasicDescription,
    /// The bus name hosts show: the plugin port's, a placeholder's, or one the host set.
    pub name: Option<CFRetained<CFString>>,
    /// The layout the host set, kept while its width matches the format's.
    pub layout: Option<Layout>,
    /// `ShouldAllocateBuffer`.
    pub allocate: bool,
    /// The host connected another unit's output here (AU v2 `MakeConnection`), which fixes
    /// the format.
    pub connected: bool,
}

impl Element {
    fn new() -> Self {
        Self {
            format: float32_format(DEFAULT_SAMPLE_RATE, 2),
            name: None,
            layout: None,
            allocate: true,
            connected: false,
        }
    }

    /// The format's channel count.
    pub fn channels(&self) -> u32 {
        self.format.mChannelsPerFrame
    }

    /// Sets the format, dropping a layout of another width (`AUIOElement::SetStreamFormat`).
    pub fn set_format(&mut self, format: AudioStreamBasicDescription) {
        self.format = format;
        if self
            .layout
            .as_ref()
            .is_some_and(|layout| layout.channels() != format.mChannelsPerFrame)
        {
            self.layout = None;
        }
    }

    /// Sets the width, keeping the rate and the sample size. The format comes out
    /// non-interleaved, the only kind the unit renders past one channel (an element may
    /// hold interleaved mono, which [`is_float`] takes).
    pub fn set_channels(&mut self, channels: u32) {
        let bytes = sample_bytes(&self.format);
        self.set_format(AudioStreamBasicDescription {
            mFormatFlags: self.format.mFormatFlags | kAudioFormatFlagIsNonInterleaved,
            mBytesPerPacket: bytes,
            mBytesPerFrame: bytes,
            mChannelsPerFrame: channels,
            ..self.format
        });
    }
}

/// What a port's layout is, beyond its width.
#[derive(Debug, Clone, PartialEq)]
pub enum LayoutKind {
    /// Channels in order, with no speaker meaning (or a surround port without a map).
    Unknown,
    /// One channel.
    Mono,
    /// Left and right.
    Stereo,
    /// The port's speaker for each of its channels.
    Surround(Vec<u8>),
    /// Ambisonic channels in the port's ordering and normalisation.
    Ambisonic(AmbisonicConfig),
}

/// A plugin port's layout and the AU layout tags it is offered as.
#[derive(Debug, Clone, PartialEq)]
pub struct BusLayout {
    /// The port's width.
    pub channels: u32,
    /// What the channels carry.
    pub kind: LayoutKind,
    /// The AU tags of the layout, the one to report by default first.
    pub tags: Vec<AudioChannelLayoutTag>,
}

impl BusLayout {
    /// Whether `tag` is one the layout is offered as.
    pub fn has_tag(&self, tag: AudioChannelLayoutTag) -> bool {
        self.tags.contains(&tag)
    }
}

/// One plugin audio port as last read (while the unit was uninitialized).
#[derive(Debug, Clone)]
pub struct PortCache {
    /// The port's width.
    pub channels: u32,
    /// Whether it is its direction's main port.
    pub main: bool,
    /// Whether it is element 0 in the channel pairs (`SupportedNumChannels`) and the probe
    /// varies it: the main port, or with none the first (an instrument's audio input).
    pub lead: bool,
    /// Its layout and tags.
    pub layout: BusLayout,
}

/// One port layout the plugin accepted: its main widths and every bus's layout in it.
#[derive(Debug, Clone)]
pub struct ChannelCaps {
    /// The lead input port's width ([`PortCache::lead`]); 0 with no input ports.
    pub input: u32,
    /// The lead output port's width; 0 with no output ports.
    pub output: u32,
    /// Every input port's layout in this configuration, by port index.
    pub inputs: Vec<BusLayout>,
    /// Every output port's layout in this configuration, by port index.
    pub outputs: Vec<BusLayout>,
}

/// The plugin's port capabilities the buses are built from.
#[derive(Clone)]
pub struct PortSources {
    /// The plugin's audio ports; `None` for a plugin without any.
    pub ports: Option<Arc<dyn PluginAudioPortsExtension>>,
    /// Lets the probe ask for other main-port widths and layouts.
    pub configurable: Option<Arc<dyn PluginConfigurableAudioPortsExtension>>,
    /// Surround channel maps and ambisonic configs of the ports.
    pub surround: Option<Arc<dyn PluginSurroundExtension>>,
    /// Named port configurations, offered as AU bus sets.
    pub bus_sets: Option<Arc<dyn PluginAudioPortsConfigExtension>>,
    /// An effect (`aufx`, `aumf`): it gets a placeholder input when the plugin has none.
    pub effect: bool,
    /// The backend's name in log lines ("au", "auv3").
    pub label: &'static str,
}

impl std::fmt::Debug for PortSources {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PortSources")
            .field("ports", &self.ports.is_some())
            .field("configurable", &self.configurable.is_some())
            .field("surround", &self.surround.is_some())
            .field("bus_sets", &self.bus_sets.is_some())
            .field("effect", &self.effect)
            .field("label", &self.label)
            .finish()
    }
}

/// The unit's elements and the port snapshot they were built from.
#[derive(Debug, Default)]
pub struct Buses {
    /// Input elements, by element index.
    pub inputs: Vec<Element>,
    /// Output elements, by element index.
    pub outputs: Vec<Element>,
    /// The plugin's input ports, by port index.
    pub input_ports: Vec<PortCache>,
    /// The plugin's output ports, by port index.
    pub output_ports: Vec<PortCache>,
    /// Every port configuration the probe found the plugin accepts, the current one first.
    pub caps: Vec<ChannelCaps>,
    channel_info: Vec<AUChannelInfo>,
}

fn port_count(sources: &PortSources, is_input: bool) -> u32 {
    sources
        .ports
        .as_ref()
        .map_or(0, |ports| ports.audio_port_count(is_input))
}

fn read_layout(
    sources: &PortSources,
    is_input: bool,
    index: u32,
    channels: u32,
    kind: AudioPortType,
) -> BusLayout {
    let mut layout = BusLayout {
        channels,
        kind: LayoutKind::Unknown,
        tags: Vec::new(),
    };
    if channels == 0 {
        return layout;
    }
    match kind {
        AudioPortType::Surround => {
            if let Some(map) = sources
                .surround
                .as_ref()
                .and_then(|surround| surround.channel_map(is_input, index))
                .filter(|map| map.len() as u32 == channels)
            {
                layout.tags = layouts::tags_for_map(map);
                layout.kind = LayoutKind::Surround(map.to_vec());
            }
        }
        AudioPortType::Ambisonic => {
            if let Some(config) = sources
                .surround
                .as_ref()
                .and_then(|surround| surround.ambisonic_config(is_input, index))
            {
                layout.kind = LayoutKind::Ambisonic(config);
                let tag = layouts::tag_for_ambisonic(config, channels);
                if tag != 0 {
                    layout.tags.push(tag);
                }
            }
        }
        AudioPortType::Mono | AudioPortType::Unspecified if channels == 1 => {
            layout.kind = LayoutKind::Mono;
            layout.tags.push(kAudioChannelLayoutTag_Mono);
        }
        AudioPortType::Stereo | AudioPortType::Unspecified if channels == 2 => {
            layout.kind = LayoutKind::Stereo;
            layout.tags.push(kAudioChannelLayoutTag_Stereo);
        }
        _ => {}
    }
    // Nothing more specific: the channels in order, which is how they are handed over.
    if layout.tags.is_empty() {
        layout
            .tags
            .push(kAudioChannelLayoutTag_DiscreteInOrder | channels);
    }
    layout
}

/// A request for one port: `channels` wide, of the layout `layout` names when it has
/// that width.
fn request(
    is_input: bool,
    index: usize,
    channels: u32,
    layout: Option<&BusLayout>,
) -> AudioPortConfigRequest {
    let mut request = AudioPortConfigRequest {
        is_input,
        port_index: index as u32,
        channel_count: channels,
        port_type: match channels {
            1 => AudioPortType::Mono,
            2 => AudioPortType::Stereo,
            _ => AudioPortType::Unspecified,
        },
        speakers: SpeakerMask::empty(),
        ambisonic: None,
    };
    if let Some(layout) = layout.filter(|layout| layout.channels == channels) {
        match &layout.kind {
            LayoutKind::Surround(map) if map.len() as u32 == channels => {
                request.port_type = AudioPortType::Surround;
                request.speakers = SpeakerMask::from_positions(map);
            }
            LayoutKind::Ambisonic(config) => {
                request.port_type = AudioPortType::Ambisonic;
                request.ambisonic = Some(*config);
            }
            _ => {}
        }
    }
    request
}

impl Buses {
    /// The sample size every element renders (4 or 8 bytes); `None` when the host set
    /// Float32 on some and Float64 on others.
    pub fn sample_bytes(&self) -> Option<usize> {
        let mut sizes = self
            .inputs
            .iter()
            .chain(&self.outputs)
            .map(|element| sample_bytes(&element.format) as usize);
        let first = sizes.next().unwrap_or(4);
        sizes.all(|size| size == first).then_some(first)
    }

    /// The buses `sources` describe, scanned ([`scan`](Self::scan)).
    /// `[main-thread & uninitialized]`
    pub fn new(sources: &PortSources) -> Self {
        let mut buses = Self::default();
        buses.scan(sources);
        buses
    }

    /// The input or output elements.
    pub fn list(&self, is_input: bool) -> &Vec<Element> {
        if is_input {
            &self.inputs
        } else {
            &self.outputs
        }
    }

    /// The input or output elements, to change.
    pub fn list_mut(&mut self, is_input: bool) -> &mut Vec<Element> {
        if is_input {
            &mut self.inputs
        } else {
            &mut self.outputs
        }
    }

    /// The input or output port snapshot.
    pub fn ports(&self, is_input: bool) -> &Vec<PortCache> {
        if is_input {
            &self.input_ports
        } else {
            &self.output_ports
        }
    }

    /// Sets the number of elements of a scope; new ones start at the default format.
    pub fn set_count(&mut self, is_input: bool, count: usize) {
        self.list_mut(is_input).resize_with(count, Element::new);
    }

    /// Rereads the port caches from the plugin's ports, and renames and resizes the
    /// elements to match (ports past the element count get no element).
    fn refresh_ports(&mut self, sources: &PortSources) {
        for is_input in [true, false] {
            let mut cache = Vec::new();
            for index in 0..port_count(sources, is_input) {
                let Some(info) = sources
                    .ports
                    .as_ref()
                    .and_then(|ports| ports.audio_port_info(index, is_input))
                else {
                    continue;
                };
                cache.push(PortCache {
                    channels: info.channel_count,
                    main: info.flags.is_main,
                    lead: info.flags.is_main,
                    layout: read_layout(
                        sources,
                        is_input,
                        index,
                        info.channel_count,
                        info.port_type,
                    ),
                });
                if let Some(element) = self.list_mut(is_input).get_mut(index as usize) {
                    element.name = Some(CFString::from_str(&info.name));
                    element.set_channels(info.channel_count);
                }
            }
            // A scope with ports but no main one: its first port is element 0, as a host
            // sees it, so the channel pairs describe that one.
            if !cache.iter().any(|port| port.main)
                && let Some(first) = cache.first_mut()
            {
                first.lead = true;
            }
            if is_input {
                self.input_ports = cache;
            } else {
                self.output_ports = cache;
            }
        }
    }

    fn record(&self, sources: &PortSources, input: u32, output: u32) -> ChannelCaps {
        let read = |is_input| {
            (0..port_count(sources, is_input))
                .filter_map(|index| {
                    let info = sources.ports.as_ref()?.audio_port_info(index, is_input)?;
                    Some(read_layout(
                        sources,
                        is_input,
                        index,
                        info.channel_count,
                        info.port_type,
                    ))
                })
                .collect()
        };
        ChannelCaps {
            input,
            output,
            inputs: read(true),
            outputs: read(false),
        }
    }

    /// One request per port: the lead ports ([`PortCache::lead`]) at the given widths, the
    /// rest as they are, or at `non_main` when it isn't 0.
    fn main_requests(
        &self,
        main_in: u32,
        main_out: u32,
        non_main: u32,
    ) -> Vec<AudioPortConfigRequest> {
        let mut requests = Vec::new();
        for (is_input, main) in [(true, main_in), (false, main_out)] {
            for (index, port) in self.ports(is_input).iter().enumerate() {
                let channels = if port.lead {
                    main
                } else if non_main != 0 {
                    non_main
                } else {
                    port.channels
                };
                requests.push(request(is_input, index, channels, None));
            }
        }
        requests
    }

    /// Reads the ports into the elements and the caches, probes the plugin's other main-bus
    /// layouts, and adds the placeholder buses. `[main-thread & uninitialized]`
    pub fn scan(&mut self, sources: &PortSources) {
        self.caps.clear();
        self.channel_info.clear();
        self.set_count(true, port_count(sources, true) as usize);
        self.set_count(false, port_count(sources, false) as usize);
        self.refresh_ports(sources);
        self.probe(sources);
        self.add_placeholders(sources.effect);
    }

    fn probe(&mut self, sources: &PortSources) {
        let Some(configurable) = sources.configurable.clone() else {
            return;
        };
        if self.output_ports.is_empty() {
            return;
        }
        // Each scope's lead port is varied and described; a scope without ports stays at 0.
        let lead = |ports: &[PortCache]| {
            ports
                .iter()
                .find(|port| port.lead)
                .map_or(0, |port| port.channels)
        };
        let (current_in, current_out) = (lead(&self.input_ports), lead(&self.output_ports));
        // In the same-width probes, a main input widens with the output; an input that only
        // stands for element 0 (an instrument's audio input) keeps its width.
        let main_input = self.input_ports.iter().any(|port| port.main);
        let wide_input = |width: u32| match current_in {
            0 => 0,
            _ if main_input => width,
            _ => current_in,
        };
        let first = self.record(sources, current_in, current_out);
        self.caps.push(first);
        let mut moved = false;
        let mut try_pair = |buses: &mut Self, input: u32, output: u32| {
            if input == current_in && output == current_out {
                return;
            }
            // Non-main ports left alone, and moved along: a plugin may accept either.
            for non_main in [0, input] {
                let requests = buses.main_requests(input, output, non_main);
                if !configurable.can_apply_audio_port_configuration(&requests)
                    || configurable
                        .apply_audio_port_configuration(&requests)
                        .is_err()
                {
                    continue;
                }
                moved = true;
                let caps = buses.record(sources, input, output);
                buses.caps.push(caps);
            }
        };
        let inputs = if current_in > 0 {
            1..=MAX_PROBED_CHANNELS
        } else {
            0..=0
        };
        let outputs = if current_out > 0 {
            1..=MAX_PROBED_CHANNELS
        } else {
            0..=0
        };
        for input in inputs {
            for output in outputs.clone() {
                try_pair(self, input, output);
            }
        }
        for wide in WIDE_PROBED_CHANNELS {
            try_pair(
                self,
                wide_input(wide),
                if current_out > 0 { wide } else { 0 },
            );
        }
        if sources.surround.is_some() {
            for set in layouts::speaker_sets_to_probe() {
                let found = self.caps.iter().any(|caps| {
                    caps.inputs
                        .iter()
                        .chain(&caps.outputs)
                        .any(|layout| layout.has_tag(set.tag))
                });
                if found {
                    continue;
                }
                let width = set.positions.len() as u32;
                let input = wide_input(width);
                let output = if current_out > 0 { width } else { 0 };
                let mut requests = self.main_requests(input, output, 0);
                for request in &mut requests {
                    let port = &self.ports(request.is_input)[request.port_index as usize];
                    if port.lead && (!request.is_input || main_input) {
                        request.port_type = AudioPortType::Surround;
                        request.speakers = SpeakerMask::from_positions(&set.positions);
                    }
                }
                if !configurable.can_apply_audio_port_configuration(&requests)
                    || configurable
                        .apply_audio_port_configuration(&requests)
                        .is_err()
                {
                    continue;
                }
                moved = true;
                let caps = self.record(sources, input, output);
                self.caps.push(caps);
            }
        }
        if moved {
            // Back to the layout the plugin started in, named where the caches know it (the
            // probe may have left it in another layout of the same width).
            let restore = self.main_requests(current_in, current_out, 0);
            let described: Vec<AudioPortConfigRequest> = restore
                .iter()
                .map(|plain| {
                    let port = &self.ports(plain.is_input)[plain.port_index as usize];
                    request(
                        plain.is_input,
                        plain.port_index as usize,
                        plain.channel_count,
                        Some(&port.layout),
                    )
                })
                .collect();
            if configurable
                .apply_audio_port_configuration(&described)
                .is_err()
            {
                if configurable
                    .apply_audio_port_configuration(&restore)
                    .is_err()
                {
                    log::info!(
                        "{}: could not restore the {current_in}/{current_out} channel layout after \
                         probing",
                        sources.label
                    );
                }
                self.refresh_ports(sources);
            }
        }
        log::info!(
            "{}: {} probed channel layouts",
            sources.label,
            self.caps.len()
        );
    }

    /// AU needs an output element (a note effect has no audio output), and an effect an
    /// input element: placeholders that render silence; the plugin is told its real ports.
    fn add_placeholders(&mut self, effect: bool) {
        if self.outputs.is_empty() {
            self.set_count(false, 1);
            self.outputs[0].name = Some(CFString::from_str("Output"));
        }
        if effect && self.inputs.is_empty() {
            self.set_count(true, 1);
            self.inputs[0].name = Some(CFString::from_str("Input"));
        }
    }

    /// A unit for a plugin with no audio ports at all: a plain stereo effect.
    pub fn is_effect_facade(&self) -> bool {
        self.input_ports.is_empty()
            && self.output_ports.is_empty()
            && !self.inputs.is_empty()
            && !self.outputs.is_empty()
    }

    /// `SupportedNumChannels`: the main-bus pairs the plugin takes.
    pub fn channel_info(&mut self) -> &[AUChannelInfo] {
        if self.channel_info.is_empty() {
            let mut info: Vec<AUChannelInfo> = Vec::new();
            if !self.caps.is_empty() {
                for caps in &self.caps {
                    let pair = AUChannelInfo {
                        inChannels: caps.input as i16,
                        outChannels: caps.output as i16,
                    };
                    if !info.iter().any(|seen| {
                        seen.inChannels == pair.inChannels && seen.outChannels == pair.outChannels
                    }) {
                        info.push(pair);
                    }
                }
            } else if self.is_effect_facade() {
                info.push(AUChannelInfo {
                    inChannels: PLACEHOLDER_CHANNELS as i16,
                    outChannels: PLACEHOLDER_CHANNELS as i16,
                });
            } else if !self.output_ports.is_empty() {
                // The lead pair only; other ports' widths would be refused on element 0.
                let widths = |ports: &[PortCache]| {
                    let mut widths: Vec<u32> = ports
                        .iter()
                        .filter(|port| port.lead)
                        .map(|port| port.channels)
                        .collect();
                    if widths.is_empty() {
                        widths.push(0);
                    }
                    widths.sort_unstable();
                    widths.dedup();
                    widths
                };
                for input in widths(&self.input_ports) {
                    for output in widths(&self.output_ports) {
                        info.push(AUChannelInfo {
                            inChannels: input as i16,
                            outChannels: output as i16,
                        });
                    }
                }
            }
            self.channel_info = info;
        }
        &self.channel_info
    }

    /// Whether a stream format of `channels` is allowed on an element (the width only; the
    /// sample format is checked apart). While initialized only the ports' own widths are:
    /// another layout can only be applied to an inactive plugin.
    pub fn valid_channels(
        &self,
        is_input: bool,
        element: usize,
        channels: u32,
        initialized: bool,
    ) -> bool {
        let ports = self.ports(is_input);
        let Some(port) = ports.get(element) else {
            // A placeholder: only element 0 of a scope without ports exists.
            if !(ports.is_empty() && element == 0) {
                return false;
            }
            return !self.is_effect_facade() || channels == PLACEHOLDER_CHANNELS;
        };
        if channels == port.channels {
            return true;
        }
        if initialized {
            return false;
        }
        self.caps.iter().any(|caps| {
            let layouts = if is_input {
                &caps.inputs
            } else {
                &caps.outputs
            };
            layouts
                .get(element)
                .is_some_and(|layout| layout.channels == channels)
        })
    }

    /// The probed layout `tag` stands for on an element at `channels`, if any.
    pub fn layout_for_tag(
        &self,
        is_input: bool,
        element: usize,
        tag: AudioChannelLayoutTag,
        channels: u32,
    ) -> Option<&BusLayout> {
        let port = self.ports(is_input).get(element)?;
        let carries = |layout: &&BusLayout| layout.channels == channels && layout.has_tag(tag);
        std::iter::once(&port.layout)
            .chain(self.caps.iter().filter_map(|caps| {
                if is_input {
                    caps.inputs.get(element)
                } else {
                    caps.outputs.get(element)
                }
            }))
            .find(carries)
    }

    /// The tag an element's layout is reported as: the one the host set (when its width
    /// still matches and the plugin takes it), else the port's default, else a probed one.
    pub fn effective_tag(&self, is_input: bool, element: usize) -> AudioChannelLayoutTag {
        let (Some(port), Some(bus)) = (
            self.ports(is_input).get(element),
            self.list(is_input).get(element),
        ) else {
            return 0;
        };
        let channels = bus.channels();
        if let Some(layout) = bus
            .layout
            .as_ref()
            .filter(|layout| layout.channels() == channels)
        {
            let tag = layouts::tag_of(layout);
            if tag != 0
                && self
                    .layout_for_tag(is_input, element, tag, channels)
                    .is_some()
            {
                return tag;
            }
        }
        if port.layout.channels == channels
            && let Some(&tag) = port.layout.tags.first()
        {
            return tag;
        }
        self.caps
            .iter()
            .filter_map(|caps| {
                if is_input {
                    caps.inputs.get(element)
                } else {
                    caps.outputs.get(element)
                }
            })
            .find(|layout| layout.channels == channels)
            .and_then(|layout| layout.tags.first().copied())
            .unwrap_or(0)
    }

    /// `SupportedChannelLayoutTags` of an element with a port behind it.
    pub fn tags(&self, is_input: bool, element: usize) -> Vec<AudioChannelLayoutTag> {
        let Some(port) = self.ports(is_input).get(element) else {
            return Vec::new();
        };
        let mut tags = Vec::new();
        let layouts = std::iter::once(&port.layout).chain(self.caps.iter().filter_map(|caps| {
            if is_input {
                caps.inputs.get(element)
            } else {
                caps.outputs.get(element)
            }
        }));
        for layout in layouts {
            for &tag in &layout.tags {
                if !tags.contains(&tag) {
                    tags.push(tag);
                }
            }
        }
        tags
    }

    /// For each plugin channel of an element, the element's channel that carries it: only
    /// a surround tag reorders anything.
    pub fn channel_order(&self, is_input: bool, element: usize) -> Vec<u32> {
        let channels = self
            .list(is_input)
            .get(element)
            .map_or(0, Element::channels);
        let in_order: Vec<u32> = (0..channels).collect();
        let Some(port) = self.ports(is_input).get(element) else {
            return in_order;
        };
        let LayoutKind::Surround(map) = &port.layout.kind else {
            return in_order;
        };
        if port.layout.channels != channels || map.len() as u32 != channels {
            return in_order;
        }
        layouts::channel_order(self.effective_tag(is_input, element), map).unwrap_or(in_order)
    }

    /// Pushes the layout the host settled on into the plugin before it activates, when it
    /// isn't the ports' own. `false` when the plugin refuses it, which must fail the
    /// initialization: rendering with element widths the ports don't have overruns.
    pub fn apply_formats(&mut self, sources: &PortSources) -> bool {
        let Some(configurable) = sources.configurable.clone() else {
            return true;
        };
        if self.caps.is_empty() || sources.ports.is_none() {
            return true;
        }
        let mut mismatch = false;
        let mut requests = Vec::new();
        for is_input in [true, false] {
            let elements = self.list(is_input).len();
            for (index, port) in self.ports(is_input).iter().enumerate().take(elements) {
                let channels = self.list(is_input)[index].channels();
                let tag = self.effective_tag(is_input, index);
                let wanted = (tag != 0)
                    .then(|| self.layout_for_tag(is_input, index, tag, channels))
                    .flatten();
                mismatch |=
                    channels != port.channels || (wanted.is_some() && !port.layout.has_tag(tag));
                requests.push(request(is_input, index, channels, wanted));
            }
        }
        if !mismatch {
            return true;
        }
        if let Err(error) = configurable.apply_audio_port_configuration(&requests) {
            log::info!(
                "{}: the plugin refused the host's port layout: {error}",
                sources.label
            );
            return false;
        }
        self.refresh_ports(sources);
        true
    }

    /// Element counts are writable on a scope whose port count differs between two of
    /// the plugin's bus sets.
    pub fn bus_count_writable(sources: &PortSources, is_input: bool) -> bool {
        let Some(sets) = sources
            .bus_sets
            .as_ref()
            .filter(|_| sources.ports.is_some())
        else {
            return false;
        };
        let mut counts = (0..sets.config_count())
            .filter_map(|index| sets.config(index))
            .map(|config| {
                if is_input {
                    config.input_port_count
                } else {
                    config.output_port_count
                }
            });
        let Some(first) = counts.next() else {
            return false;
        };
        counts.any(|count| count != first)
    }

    /// The bus set with `count` ports in a scope, changing the rest the least: the other
    /// scope's port count first, then the main buses, the plugin's first on a tie.
    pub fn bus_set_for(&self, sources: &PortSources, is_input: bool, count: u32) -> Option<u32> {
        let sets = sources.bus_sets.as_ref()?;
        let other = port_count(sources, !is_input);
        let main = |ports: &[PortCache]| {
            ports
                .iter()
                .find(|port| port.main)
                .map(|port| port.channels)
        };
        let (main_in, main_out) = (main(&self.input_ports), main(&self.output_ports));
        let mut chosen = None;
        let mut best = -1;
        for index in 0..sets.config_count() {
            let Some(config) = sets.config(index) else {
                continue;
            };
            let (ours, theirs) = if is_input {
                (config.input_port_count, config.output_port_count)
            } else {
                (config.output_port_count, config.input_port_count)
            };
            if ours != count {
                continue;
            }
            let mut score = 0;
            if theirs == other {
                score += 2;
            }
            if config.main_input.map(|(channels, _)| channels) == main_in
                && config.main_output.map(|(channels, _)| channels) == main_out
            {
                score += 1;
            }
            if score > best {
                best = score;
                chosen = Some(config.id);
            }
        }
        chosen
    }

    /// How many input or output ports the plugin has now; 0 without audio ports.
    pub fn port_count(sources: &PortSources, is_input: bool) -> u32 {
        port_count(sources, is_input)
    }
}

#[cfg(test)]
mod tests;
