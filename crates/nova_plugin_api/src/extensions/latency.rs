/// The plugin's latency. Backends remember the last value across deactivation (Studio
/// One reads VST3 latency while inactive for offline renders).
pub trait PluginLatencyExtension: Send + Sync + 'static {
    /// In samples. `[non-realtime & thread-safe]`
    fn latency_frames(&self) -> u32;
}
