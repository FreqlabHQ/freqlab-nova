/// A MIDI controller as hosts map them to parameters: VST3 `ControllerNumbers` and
/// `Midi2Controller`, the messages AU and the standalone route through MIDI learn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MidiController {
    /// Control change 0..=127.
    Cc(u8),
    /// Channel aftertouch.
    ChannelPressure,
    /// The pitch wheel (14-bit).
    PitchBend,
    /// A program change; the program number is the controller's value.
    ProgramChange,
    /// Polyphonic aftertouch, of any key.
    PolyPressure,
    /// A MIDI 2.0 registered controller (MIDI 1.0's RPN): bank and index 0..=127, with a
    /// 32-bit value.
    Registered {
        /// The bank (RPN MSB).
        bank: u8,
        /// The index within the bank (RPN LSB).
        index: u8,
    },
    /// A MIDI 2.0 assignable controller (MIDI 1.0's NRPN): bank and index 0..=127, with a
    /// 32-bit value.
    Assignable {
        /// The bank (NRPN MSB).
        bank: u8,
        /// The index within the bank (NRPN LSB).
        index: u8,
    },
}

impl MidiController {
    /// Whether it is a MIDI 2.0 registered or assignable controller, which MIDI 1.0 hosts
    /// can't map (AU, VST3's `IMidiMapping`).
    pub const fn is_midi2(self) -> bool {
        matches!(self, Self::Registered { .. } | Self::Assignable { .. })
    }
}

/// The plugin maps MIDI controllers to its own parameters, so hosts that turn controller
/// messages into parameter changes (VST3 `IMidiMapping`) send them as those parameters.
///
/// Without it, a backend whose format has no MIDI controller messages of its own (VST3)
/// keeps them as MIDI by mapping each controller of each channel the plugin reads to a
/// hidden proxy parameter of its own.
pub trait PluginMidiMappingExtension: Send + Sync + 'static {
    /// The parameter `controller` on `channel` (0..=15) of note port `port` drives.
    /// `[non-realtime & thread-safe]`
    fn controller_param(&self, port: u16, channel: u8, controller: MidiController) -> Option<u32>;

    /// Every mapping, for formats that list them (AU `AllParameterMIDIMappings`).
    /// `[non-realtime & thread-safe]`
    fn mappings(&self) -> Vec<MidiMapping> {
        Vec::new()
    }
}

/// One controller mapped to a parameter, on the plugin's first note port.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MidiMapping {
    /// 0..=15; `None` for every channel.
    pub channel: Option<u8>,
    /// The controller whose messages move the parameter.
    pub controller: MidiController,
    /// ID of the parameter the controller moves.
    pub param_id: u32,
}

/// Live MIDI learn: the host passes on a controller the user moved while the plugin may
/// be listening for one (VST3 `IMidiLearn::onLiveMIDIControllerInput`).
pub trait PluginMidiLearnExtension: Send + Sync + 'static {
    /// True when the plugin took the controller (assigned it to a parameter). The host
    /// then re-reads [`PluginMidiMappingExtension`]. `[main-thread]`
    fn on_live_controller(&self, port: u16, channel: u8, controller: MidiController) -> bool;

    /// The host maps `mapping`'s controller to its parameter (AU
    /// `AddParameterMIDIMapping`). False when the plugin refuses. `[main-thread]`
    fn assign(&self, _mapping: MidiMapping) -> bool {
        false
    }

    /// The host removes a mapping (AU `RemoveParameterMIDIMapping`). `[main-thread]`
    fn unassign(&self, _mapping: MidiMapping) -> bool {
        false
    }

    /// The next controller the plugin receives moves `param_id` (`None` stops waiting): the
    /// host's own learn button (AU `HotMapParameterMIDIMapping`). `[main-thread]`
    fn learn(&self, _param_id: Option<u32>) -> bool {
        false
    }

    /// The parameter waiting for a controller. `[main-thread]`
    fn learning(&self) -> Option<u32> {
        None
    }
}
