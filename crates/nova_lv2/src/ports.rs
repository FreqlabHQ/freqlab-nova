//! Which port is which, and where the host connected each.
//!
//! The indices follow `nova_lv2_sys::ports::Layout`, which the build's Turtle follows too:
//! the parameters in the plugin's release order (`PluginParamsQuery::release_order`), then
//! the audio ports of its layout (the default, or the variant's), inputs before outputs.

use std::ffi::c_void;
use std::sync::atomic::{AtomicPtr, Ordering};

use nova_lv2_sys::ports::{Layout, ParamPort};
use nova_plugin_api::layout::{AmbisonicConfig, ChannelLayout, IoConfig, LayoutKind, SpeakerMask};
use nova_plugin_api::{
    AudioPortConfigRequest, PluginAudioPortsExtension, PluginInstance, PluginParamsQuery,
};

/// Gives the plugin's main ports the layouts of `config`, a layout variant's, before its
/// processor is made: false when it can't take them. `[instantiation]`
pub(crate) fn configure(core: &dyn PluginInstance, config: IoConfig) -> bool {
    let Some(configurable) = core.configurable_audio_ports() else {
        return false;
    };
    let request = |is_input: bool, layout: &ChannelLayout| AudioPortConfigRequest {
        is_input,
        port_index: 0,
        channel_count: layout.channels,
        port_type: layout.port_type(),
        speakers: SpeakerMask::from_bits(layout.channel_mask()),
        ambisonic: matches!(layout.kind, LayoutKind::Ambisonic(_))
            .then_some(AmbisonicConfig::ACN_SN3D),
    };
    let mut requests = Vec::with_capacity(2);
    if let Some(input) = config.input {
        requests.push(request(true, input));
    }
    requests.push(request(false, config.output));
    configurable
        .apply_audio_port_configuration(&requests)
        .inspect_err(|error| log::debug!("lv2: the layout was refused: {error}"))
        .is_ok()
}

/// Every port of one instance by role.
#[derive(Debug, Clone, Default)]
pub(crate) struct PortMap {
    /// Control inputs: each one's port index and parameter ID.
    pub(crate) inputs: Vec<(u32, u32)>,
    /// Control outputs (read-only parameters): each one's port index and parameter ID.
    pub(crate) outputs: Vec<(u32, u32)>,
    /// The bypass parameter the enabled port drives.
    pub(crate) bypass: Option<u32>,
    /// Each audio input port's first port index and channel count.
    pub(crate) audio_inputs: Vec<(u32, u32)>,
    /// Each audio output port's first port index and channel count.
    pub(crate) audio_outputs: Vec<(u32, u32)>,
    /// How many ports there are.
    pub(crate) count: u32,
}

impl PortMap {
    /// The ports of a plugin with `params` and audio `ports`. `[non-realtime]`
    pub(crate) fn build(
        params: &dyn PluginParamsQuery,
        ports: Option<&dyn PluginAudioPortsExtension>,
    ) -> Self {
        let mut order = params.release_order();
        if order.is_empty() {
            order = (0..params.count())
                .filter_map(|index| params.get_info(index).map(|info| info.id))
                .collect();
        }
        let mut bypass = None;
        let kinds: Vec<ParamPort> = order
            .iter()
            .map(|&id| match params.get_info_by_id(id) {
                None => ParamPort::Retired,
                Some(info) if info.flags.is_bypass => {
                    bypass = Some(id);
                    ParamPort::Bypass
                }
                Some(info) if info.flags.is_readonly => ParamPort::Output,
                Some(_) => ParamPort::Input,
            })
            .collect();
        let channels = |is_input: bool| -> Vec<u32> {
            ports.map_or_else(Vec::new, |ports| {
                (0..ports.audio_port_count(is_input))
                    .map(|index| {
                        ports
                            .audio_port_info(index, is_input)
                            .map_or(0, |info| info.channel_count)
                    })
                    .collect()
            })
        };
        let layout = Layout::new(kinds, &channels(true), &channels(false));
        let mut map = Self {
            bypass,
            audio_inputs: layout.inputs,
            audio_outputs: layout.outputs,
            count: layout.count,
            ..Self::default()
        };
        for (&id, (kind, index)) in order.iter().zip(layout.params) {
            match (kind, index) {
                (ParamPort::Input, Some(index)) => map.inputs.push((index, id)),
                (ParamPort::Output, Some(index)) => map.outputs.push((index, id)),
                _ => {}
            }
        }
        map
    }
}

/// Where the host connected each port, or null. `connect_port` and `run` are both in
/// LV2's audio class, so they never race; the atomics only keep the table `Sync`.
#[derive(Debug)]
pub(crate) struct Connections(Box<[AtomicPtr<c_void>]>);

impl Connections {
    pub(crate) fn new(count: u32) -> Self {
        Self(
            (0..count)
                .map(|_| AtomicPtr::new(std::ptr::null_mut()))
                .collect(),
        )
    }

    /// `connect_port`: a port the plugin doesn't have is ignored. `[realtime-safe]`
    pub(crate) fn connect(&self, port: u32, data: *mut c_void) {
        if let Some(slot) = self.0.get(port as usize) {
            slot.store(data, Ordering::Relaxed);
        }
    }

    /// Where port `port` is connected; null when it isn't (or doesn't exist).
    /// `[realtime-safe]`
    pub(crate) fn get(&self, port: u32) -> *mut c_void {
        self.0
            .get(port as usize)
            .map_or(std::ptr::null_mut(), |slot| slot.load(Ordering::Relaxed))
    }

    /// A control port's value, when it is connected. `[realtime-safe]`
    pub(crate) fn read_control(&self, port: u32) -> Option<f32> {
        let pointer = self.get(port).cast::<f32>();
        // SAFETY: a control port is connected to one `float` the host keeps valid for the
        // run (`connect_port`'s contract), or to null.
        (!pointer.is_null()).then(|| unsafe { pointer.read() })
    }

    /// Writes a control output, when it is connected. `[realtime-safe]`
    pub(crate) fn write_control(&self, port: u32, value: f32) {
        let pointer = self.get(port).cast::<f32>();
        if !pointer.is_null() {
            // SAFETY: as in `read_control`; the plugin owns an output port's value.
            unsafe { pointer.write(value) };
        }
    }
}
