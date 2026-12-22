/// How long the output keeps sounding after the input stops.
pub trait PluginTailExtension: Send + Sync + 'static {
    /// In samples; `u32::MAX` for infinite. `[realtime-safe & thread-safe]`
    fn tail_frames(&self) -> u32;
}
