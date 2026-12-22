use crate::{AudioPortConfigRequest, PluginResult};

/// Port layouts the host asks for: CLAP configurable-audio-ports, VST3
/// `setBusArrangements`, AU stream formats and channel layouts.
pub trait PluginConfigurableAudioPortsExtension: Send + Sync + 'static {
    /// Whether every request can be met at once (VST3 hosts probe with this).
    /// `[non-realtime & thread-safe]`
    ///
    /// The backend refuses this while a processor or lifecycle callback is active.
    fn can_apply_audio_port_configuration(&self, requests: &[AudioPortConfigRequest]) -> bool;

    /// Applies the requests, all or none. `[non-realtime]`
    ///
    /// The backend refuses this while a processor or lifecycle callback is active.
    ///
    /// # Errors
    ///
    /// When any request can't be met or names a port that doesn't exist; nothing is then
    /// changed. Hosts and wrappers probe many layouts, so a refusal is routine.
    fn apply_audio_port_configuration(
        &self,
        requests: &[AudioPortConfigRequest],
    ) -> PluginResult<()>;
}
