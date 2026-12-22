use crate::AudioPortInfo;

/// The plugin's audio ports (buses).
pub trait PluginAudioPortsExtension: Send + Sync + 'static {
    /// `[realtime-safe & thread-safe]`
    fn audio_port_count(&self, is_input: bool) -> u32;

    /// `[non-realtime & thread-safe]`
    fn audio_port_info(&self, index: u32, is_input: bool) -> Option<AudioPortInfo>;
}
