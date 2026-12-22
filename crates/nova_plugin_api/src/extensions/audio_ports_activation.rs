/// The host switches individual audio ports on and off (an unused sidechain, a disabled
/// output bus): CLAP audio-ports-activation, VST3 `activateBus`.
pub trait PluginAudioPortsActivationExtension: Send + Sync + 'static {
    /// Records whether port `port_index` (input or output) is active. Returns false for a
    /// port that doesn't exist. Hosts call it from the main thread or, while processing,
    /// from the audio thread. `[realtime-safe]`
    fn set_active(&self, is_input: bool, port_index: u32, active: bool) -> bool;
}
